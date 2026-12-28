//! Empty pages of the title's heaps leave RAM while the PC is short of it.
//!
//! Periodic working-set reclaimer for idle zero-filled heap blocks:
//! The title's console-sized heaps often hold ~2+ GB of all-zero pages in
//! physical RAM. When free physical RAM drops below 6 GiB (until 8 GiB is free),
//! an idle-priority background thread inspects committed heap blocks via
//! `K32QueryWorkingSetEx` + `ReadProcessMemory` and removes verified 64 KiB
//! all-zero blocks from the working set (`VirtualUnlock`). Nothing is discarded:
//! Windows compresses zeros near-instantly and brings any page back on access.
//! Controlled by `DAGGER_TRIM_EMPTY_PAGES` (on by default; set `0` to disable).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::thread::Thread;
use std::time::Duration;

const KERNEL_PAGE: usize = 4096;
const BLOCK: usize = 64 << 10;
const BLOCK_PAGES: usize = BLOCK / KERNEL_PAGE;
/// Asked about and given back at a time.
const STEP: usize = 1 << 20;
/// Free RAM under which walks start (6 GiB), and at which they stop (8 GiB).
const WANT: u64 = 6 << 30;
const ENOUGH: u64 = 8 << 30;
/// Between walks while RAM stays short. Doubles up to `REST_MOST` while finding little.
const REST: Duration = Duration::from_secs(60);
const REST_MOST: Duration = Duration::from_secs(600);
const LITTLE: u64 = 32 << 20;
const BACK_MOST: u8 = 2;

static WANTED: AtomicBool = AtomicBool::new(false);
static TOTAL_TRIMMED: AtomicU64 = AtomicU64::new(0);

fn wanted(previous: bool, headroom: Option<(u64, u64)>) -> bool {
    headroom.map_or(previous, |(_, physical)| physical < if previous { ENOUGH } else { WANT })
}

pub(crate) fn phys_headroom() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` initialized to struct size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        Some((mem.ullAvailPageFile, mem.ullAvailPhys))
    } else {
        None
    }
}

/// Called once per second from `heaps::second`. Only wakes the idle walker thread.
pub(crate) fn second(headroom: Option<(u64, u64)>) {
    static THREAD: OnceLock<Option<Thread>> = OnceLock::new();
    let before = WANTED.load(Relaxed);
    let now = wanted(before, headroom);
    WANTED.store(now, Relaxed);
    if !now || before {
        return;
    }
    let thread = THREAD.get_or_init(|| {
        static ON: OnceLock<bool> = OnceLock::new();
        if !crate::perf_flags::env_bool(&ON, "DAGGER_TRIM_EMPTY_PAGES", "empty title heap page trimmer") {
            return None;
        }
        let made = std::thread::Builder::new().name("dagger-empty-pages".into()).spawn(run);
        made.ok().map(|handle| handle.thread().clone())
    });
    if let Some(thread) = thread {
        thread.unpark();
    }
}

fn run() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE};
    // SAFETY: lowers only this background worker thread to idle priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE) };
    let mut walk = Walk::default();
    let mut rest = REST;
    loop {
        if !WANTED.load(Relaxed) {
            std::thread::park();
            continue;
        }
        if crate::pipeline::bulk_building() {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let mut bytes = 0u64;
        for (base, len) in crate::regions::committed_heaps() {
            bytes += walk.heap(base, len, || {
                std::thread::sleep(Duration::from_millis(1));
                WANTED.load(Relaxed) && !crate::pipeline::bulk_building()
            });
        }
        if bytes > 0 {
            let total = TOTAL_TRIMMED.fetch_add(bytes, Relaxed) + bytes;
            tracing::debug!(
                trimmed_mb = bytes >> 20,
                total_trimmed_mb = total >> 20,
                "empty pages: trimmed zero-filled title heap pages from working set"
            );
        }
        rest = if bytes < LITTLE { (rest * 2).min(REST_MOST) } else { REST };
        std::thread::park_timeout(rest);
    }
}

struct Walk {
    /// Blocks taken out, by address: how often each returned to RAM.
    out: HashMap<usize, u8>,
    asked: Vec<[usize; 2]>,
    bytes: Vec<u128>,
}

impl Default for Walk {
    fn default() -> Self {
        Self {
            out: HashMap::new(),
            asked: Vec::with_capacity(STEP / KERNEL_PAGE),
            bytes: vec![0; BLOCK / size_of::<u128>()],
        }
    }
}

impl Walk {
    /// Takes empty 64 KiB blocks of `[base, base + len)` out of RAM, returning bytes trimmed.
    fn heap(&mut self, base: usize, len: usize, go_on: impl Fn() -> bool) -> u64 {
        let end = (base.saturating_add(len)) & !(BLOCK - 1);
        let mut at = base.next_multiple_of(BLOCK);
        let mut given = 0;
        while at < end && go_on() {
            let to = (at + STEP).min(end);
            given += self.step(at, to);
            at = to;
        }
        given
    }

    fn step(&mut self, from: usize, to: usize) -> u64 {
        if !in_ram(from, to, &mut self.asked) {
            return 0;
        }
        let (mut given, mut start) = (0, None);
        for at in (from..to).step_by(BLOCK) {
            let first = (at - from) / KERNEL_PAGE;
            let present = self.empty(at, first);
            if present == 0 {
                if let Some(start) = start.take() {
                    take_out(start, at);
                }
                continue;
            }
            given += (present * KERNEL_PAGE) as u64;
            start.get_or_insert(at);
        }
        if let Some(start) = start {
            take_out(start, to);
        }
        given
    }

    fn empty(&mut self, at: usize, first: usize) -> usize {
        const VALID: usize = 1;
        const LOCKED_OR_LARGE: usize = 3 << 22;
        let pages: [usize; BLOCK_PAGES] = std::array::from_fn(|i| self.asked[first + i][1]);
        let present = pages.iter().filter(|&&p| p & VALID != 0).count();
        if present == 0 || pages.iter().any(|&p| p & VALID != 0 && p & LOCKED_OR_LARGE != 0) {
            return 0;
        }
        if self.out.get(&at).is_some_and(|&back| back >= BACK_MOST) {
            return 0;
        }
        let mut i = 0;
        while i < BLOCK_PAGES {
            let run = pages[i..].iter().take_while(|&&p| p & VALID != 0).count();
            let n = if i == 0 { run.min(1) } else { run };
            if n != 0 && !zeros(at + i * KERNEL_PAGE, n * KERNEL_PAGE, &mut self.bytes) {
                return 0;
            }
            i += n.max(1);
        }
        self.out.entry(at).and_modify(|back| *back += 1).or_insert(0);
        present
    }
}

fn in_ram(from: usize, to: usize, asked: &mut Vec<[usize; 2]>) -> bool {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    asked.clear();
    asked.extend((from..to).step_by(KERNEL_PAGE).map(|at| [at, 0]));
    // SAFETY: queries working-set residency for our own process without faulting pages in.
    unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), size_of_val(&asked[..]) as u32) != 0 }
}

fn zeros(at: usize, len: usize, bytes: &mut [u128]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let bytes = &mut bytes[..len / size_of::<u128>()];
    let mut got = 0;
    // SAFETY: kernel-checked read of our own process memory into `bytes`.
    let read = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_mut_ptr().cast(), len, &mut got) };
    read != 0 && got == len && bytes.iter().all(|&b| b == 0)
}

fn take_out(from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    // SAFETY: removes unlocked pages from working set without modifying bytes or protection.
    unsafe { VirtualUnlock(from as *const _, to - from) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };

    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    struct TestHeap(usize, usize);

    impl TestHeap {
        fn new(blocks: usize) -> Self {
            let len = blocks * BLOCK;
            // SAFETY: fresh private allocation.
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
            assert!(!at.is_null());
            // SAFETY: committed above; writing faults every page into RAM.
            unsafe { std::ptr::write_bytes(at.cast::<u8>(), 0, len) };
            Self(at as usize, len)
        }

        fn write(&self, at: usize, byte: u8) {
            // SAFETY: inside committed allocation.
            unsafe { ((self.0 + at) as *mut u8).write_volatile(byte) };
        }

        fn read(&self, at: usize) -> u8 {
            // SAFETY: inside committed allocation.
            unsafe { ((self.0 + at) as *const u8).read_volatile() }
        }
    }

    impl Drop for TestHeap {
        fn drop(&mut self) {
            // SAFETY: paired with VirtualAlloc above.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn hysteresis_starts_below_6gib_and_stops_above_8gib() {
        assert!(wanted(false, Some((0, (5 << 30) + 1))));
        assert!(!wanted(false, Some((0, 6 << 30))));
        assert!(wanted(true, Some((0, 7 << 30))));
        assert!(!wanted(true, Some((0, 8 << 30))));
    }

    #[test]
    fn empty_blocks_trim_safely_while_nonzero_blocks_stay_untouched() {
        let heap = TestHeap::new(4);
        // Block 0: all zeros; Block 1: non-zero byte; Block 2: all zeros; Block 3: non-zero byte in tail page.
        heap.write(BLOCK + 17, 0x5A);
        heap.write(3 * BLOCK + BLOCK - 3, 0xA5);

        let mut walk = Walk::default();
        let trimmed = walk.heap(heap.0, heap.1, || true);
        assert_eq!(trimmed, (2 * BLOCK) as u64, "exactly the 2 empty 64 KiB blocks should be trimmed");
        // Verify non-zero data is 100% preserved and trimmed zero blocks still read as 0.
        assert_eq!(heap.read(BLOCK + 17), 0x5A);
        assert_eq!(heap.read(3 * BLOCK + BLOCK - 3), 0xA5);
        assert_eq!(heap.read(0), 0);
        assert_eq!(heap.read(2 * BLOCK + 4096), 0);
    }

    #[test]
    fn repeatedly_faulted_block_is_left_alone_after_back_most() {
        let heap = TestHeap::new(1);
        let mut walk = Walk::default();
        // Trim 1 (all 16 pages in RAM -> out=0), re-fault 1 page -> trim 2 (out=1),
        // re-fault 1 page -> trim 3 (out=2), re-fault 1 page -> stops trimming (0)!
        assert_eq!(walk.heap(heap.0, heap.1, || true), BLOCK as u64);
        heap.write(0, 0);
        assert!(walk.heap(heap.0, heap.1, || true) >= KERNEL_PAGE as u64);
        heap.write(0, 0);
        assert!(walk.heap(heap.0, heap.1, || true) >= KERNEL_PAGE as u64);
        heap.write(0, 0);
        assert_eq!(walk.heap(heap.0, heap.1, || true), 0, "hot zero block must stop being trimmed after BACK_MOST");
    }
}
