//! `DAGGER_SPIN_FIXES` (on by default; `0`/`off` disables, `live` places asleep):
//! three hot CPU synchronization / allocation functions in retail 1.0.2.1 that
//! keep cache lines bouncing or run repeated 64-bit divisions on every frame,
//! made cheaper with 100% identical semantics.
//!
//! Low-contention TTAS spin-lock and job-queue retry patches:
//!
//! 1. The title's lock (`+0x4b40`) spins on a blind `lock cmpxchg` of the owner
//!    word, bouncing the cache line across waiting cores on every iteration.
//!    Only the spin phase (`+0x4b8a..+0x4bab`) jumps to our TTAS+`pause` stub
//!    (capped at `SPIN_CAP = 1024`), leaving `+0x4b40`'s entry bytes untouched.
//! 2. The 2048-slot job queue pop (`+0x4d9da60`) retries with `pause` after a
//!    lost CAS or on an unpublished slot, eliminating HT sibling starvation on
//!    6C/12T CPUs with identical ordering and outputs.
//! 3. The frame heaps' allocator (`+0x31e30`) runs two loops of 64-bit `div`
//!    per allocation. Our detour computes the exact same alignment via fast
//!    bitmasks for powers of two / `0x30` and bumps the same atomic state word,
//!    falling back to the title's original function for any edge case.
//!
//! Every site is byte-verified before patching; another build is left untouched.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const SWITCH: &str = "DAGGER_SPIN_FIXES";

/// The most turns of the lock's spin before the title's wait (the title's locks ask for 1000).
const SPIN_CAP: u32 = 1024;
/// The owner word of a free lock.
const FREE: u64 = 0xffff_ffff_0000_0000;

struct Site {
    at: usize,
    what: &'static str,
    bytes: &'static [u8],
}

/// Returns descriptions of every site whose bytes differ from the expected retail build.
///
/// # Safety
/// `base..base + size` is a readable mapped image.
unsafe fn differing(base: usize, size: usize, sites: &[&Site]) -> Vec<String> {
    let mut bad = Vec::new();
    for s in sites {
        if s.at.checked_add(s.bytes.len()).is_none_or(|end| end > size) {
            bad.push(format!("{} (+{:#x} past image end)", s.what, s.at));
            continue;
        }
        // SAFETY: range checked within `base..base + size`.
        let actual = unsafe { std::slice::from_raw_parts((base + s.at) as *const u8, s.bytes.len()) };
        if actual != s.bytes {
            bad.push(format!("{} (+{:#x})", s.what, s.at));
        }
    }
    bad
}

/// `test ebp, ebp; je slow; movabs r14, FREE; spin: mov rax, r14; lock cmpxchg [rsi], r15;
/// je taken; call pause; dec ebp; jne spin`.
const SPIN: Site = Site {
    at: 0x4b8a,
    what: "the lock's spin",
    bytes: &[
        0x85, 0xed, 0x74, 0x1d, 0x49, 0xbe, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x4c,
        0x89, 0xf0, 0xf0, 0x4c, 0x0f, 0xb1, 0x3e, 0x74, 0x3d, 0xe8, 0x79, 0x6a, 0xf4, 0x04, 0xff,
        0xcd, 0x75, 0xed,
    ],
};
/// Where it goes on when its turns run out: `movabs r14, FREE; cmp rbx, r14`.
const SLOW: Site = Site {
    at: 0x4bab,
    what: "the lock's wait",
    bytes: &[
        0x49, 0xbe, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x4c, 0x39, 0xf3,
    ],
};
/// Where it goes on with the lock taken: `mov dword [rsi+0x10], 1`.
const TAKEN: Site = Site {
    at: 0x4bdf,
    what: "the lock taken",
    bytes: &[0xc7, 0x46, 0x10, 0x01, 0x00, 0x00, 0x00],
};
/// The leaf the title's spin calls: `pause; ret`.
const PAUSE: Site = Site {
    at: 0x4f4_b620,
    what: "the pause",
    bytes: &[0xf3, 0x90, 0xc3],
};

/// The pop, whole, with its padding.
const POP: Site = Site {
    at: 0x4d9_da60,
    what: "the job queue's pop",
    bytes: &[
        0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2, 0x41, 0x81, 0xe0, 0xff, 0x07, 0x00, 0x00,
        0x8d, 0x42, 0x01, 0x46, 0x8b, 0x4c, 0x81, 0x08, 0x41, 0x39, 0xc1, 0x75, 0x20, 0x89, 0xd0,
        0xf0, 0x44, 0x0f, 0xb1, 0x49, 0x04, 0x39, 0xc2, 0x75, 0xdb, 0x4a, 0x8b, 0x84, 0xc1, 0x08,
        0x20, 0x00, 0x00, 0x81, 0xc2, 0x00, 0x08, 0x00, 0x00, 0x42, 0x89, 0x54, 0x81, 0x08, 0xc3,
        0x79, 0xc2, 0x31, 0xc0, 0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
        0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
    ],
};
/// The pop's first three instructions: where the jump to ours goes.
const POP_HEAD: usize = 8;
/// The same pop with its retries through `pause`:
/// ```text
/// 00 reload:  mov eax, [rcx+4]
/// 03 retry:   mov r8d, eax; mov edx, eax; and r8d, 7ffh; lea eax, [rdx+1]
/// 12          mov r9d, [rcx+r8*4+8]; cmp r9d, eax; jne unready
/// 1c          mov eax, edx; lock cmpxchg [rcx+4], r9d; cmp edx, eax; jne lost
/// 28          mov rax, [rcx+r8*8+2008h]; add edx, 800h; mov [rcx+r8*4+8], edx; ret
/// 3c unready: js empty; pause; jmp reload
/// 42 lost:    pause; jmp retry        ; eax holds the position the exchange found
/// 46 empty:   xor eax, eax; ret
/// ```
const POP_PAUSED: [u8; 80] = [
    0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2, 0x41, 0x81, 0xe0, 0xff, 0x07, 0x00, 0x00, 0x8d,
    0x42, 0x01, 0x46, 0x8b, 0x4c, 0x81, 0x08, 0x41, 0x39, 0xc1, 0x75, 0x20, 0x89, 0xd0, 0xf0, 0x44,
    0x0f, 0xb1, 0x49, 0x04, 0x39, 0xc2, 0x75, 0x1a, 0x4a, 0x8b, 0x84, 0xc1, 0x08, 0x20, 0x00, 0x00,
    0x81, 0xc2, 0x00, 0x08, 0x00, 0x00, 0x42, 0x89, 0x54, 0x81, 0x08, 0xc3, 0x78, 0x08, 0xf3, 0x90,
    0xeb, 0xbe, 0xf3, 0x90, 0xeb, 0xbd, 0x31, 0xc0, 0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
];

/// `push r15..rbx` (eight); `sub rsp, 0x38`.
const HEAP: Site = Site {
    at: 0x3_1e30,
    what: "the frame heaps' allocator",
    bytes: &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec,
        0x38,
    ],
};
/// The `lea`s that name its tables: the alignment of each class (u64), then of
/// each heap its bias (u32), base (u64), buffer (24 bytes each) and state (u64).
const TABLES: [Site; 5] = [
    Site {
        at: 0x3_1e45,
        what: "the classes' alignments",
        bytes: &[0x48, 0x8d, 0x15, 0x74, 0x67, 0x1d, 0x06],
    },
    Site {
        at: 0x3_1eb2,
        what: "the heaps' biases",
        bytes: &[0x48, 0x8d, 0x0d, 0xe7, 0xc3, 0x77, 0x07],
    },
    Site {
        at: 0x3_1eb9,
        what: "the heaps' bases",
        bytes: &[0x48, 0x8d, 0x35, 0x50, 0xc4, 0x77, 0x07],
    },
    Site {
        at: 0x3_1ece,
        what: "the heaps' buffers",
        bytes: &[0x48, 0x8d, 0x0d, 0xfb, 0xc2, 0x77, 0x07],
    },
    Site {
        at: 0x3_1ee0,
        what: "the heaps' states",
        bytes: &[0x48, 0x8d, 0x05, 0x59, 0xc4, 0x77, 0x07],
    },
];
const BUFFER_STRIDE: usize = 0x18;

/// How the fixes start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    On,
    /// Placed, the title's ways until [`set_live`].
    Asleep,
}

/// Default ON; `0`/`off`/`false`/`no` returns `None` (nothing placed);
/// `live` places asleep.
fn parse(raw: Option<&str>) -> Option<Start> {
    match raw.map(str::trim) {
        None | Some("") => Some(Start::On),
        Some(v) if v.eq_ignore_ascii_case("live") => Some(Start::Asleep),
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no") =>
        {
            None
        }
        _ => Some(Start::On),
    }
}

/// The flag as our Rust reads it, and the address of the word the stubs read.
static ON: AtomicBool = AtomicBool::new(false);
static WORD: AtomicUsize = AtomicUsize::new(0);

/// Turns the placed fixes on or off while the title runs; `false` when none was
/// placed (`SWITCH` was off at the start).
pub fn set_live(on: bool) -> bool {
    let word = WORD.load(Ordering::Acquire);
    if word == 0 {
        return false;
    }
    ON.store(on, Ordering::Relaxed);
    // SAFETY: the aligned word of our block, never freed.
    unsafe { std::sync::atomic::AtomicU32::from_ptr(word as *mut u32) }
        .store(u32::from(on), Ordering::Relaxed);
    true
}

/// Our block near the title: code in its first page, the flag in its second.
const PAGE: usize = 0x1000;
const LOCK_AT: usize = 0;
const POP_AT: usize = 0x100;

/// Code laid out at a known address, its jumps out of it 32-bit.
struct Code {
    at: usize,
    bytes: Vec<u8>,
}

impl Code {
    fn new(at: usize) -> Self {
        Self {
            at,
            bytes: Vec::new(),
        }
    }

    fn put(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// The 32-bit field at the end of the code so far, `after` bytes from its
    /// instruction's end, naming `to`. Our block is within 1 GiB of the title.
    fn field(&mut self, to: usize, after: usize) {
        let end = self.at + self.bytes.len() + 4 + after;
        let rel = i32::try_from(to as i64 - end as i64).expect("a block of ours near the title");
        self.put(&rel.to_le_bytes());
    }

    /// `jmp to` (0xe9) or `call to` (0xe8).
    fn go(&mut self, opcode: u8, to: usize) {
        self.put(&[opcode]);
        self.field(to, 0);
    }

    /// `cmp dword [flag], 0`.
    fn ask(&mut self, flag: usize) {
        self.put(&[0x83, 0x3d]);
        self.field(flag, 1);
        self.put(&[0]);
    }

    /// A short jump whose end [`Code::land`] gives.
    fn short(&mut self, opcode: u8) -> usize {
        self.put(&[opcode, 0]);
        self.bytes.len()
    }

    fn land(&mut self, from: usize) {
        let to = self.bytes.len();
        self.bytes[from - 1] = i8::try_from(to - from).expect("a short jump") as u8;
    }

    /// A short jump back to `to`.
    fn back(&mut self, opcode: u8, to: usize) {
        let rel = to as isize - (self.bytes.len() + 2) as isize;
        self.put(&[opcode, i8::try_from(rel).expect("a short jump") as u8]);
    }
}

/// The addresses the lock's stub names.
#[derive(Clone, Copy)]
struct Named {
    slow: usize,
    taken: usize,
    pause: usize,
    flag: usize,
}

/// The lock's spin: rsi the lock, r15 the owner word wanted, ebp the turns. r14 and
/// rax are free (the wait loads r14 again, and nothing reads rax).
fn lock_stub(at: usize, to: Named) -> Vec<u8> {
    let mut c = Code::new(at);
    c.put(&[0x85, 0xed]); // test ebp, ebp
    let none = c.short(0x74); // je out
    c.put(&[0x49, 0xbe]); // movabs r14, FREE
    c.put(&FREE.to_le_bytes());
    c.ask(to.flag);
    let asleep = c.short(0x74); // je the title's way
    c.put(&[0xb8]); // mov eax, SPIN_CAP
    c.put(&SPIN_CAP.to_le_bytes());
    c.put(&[0x39, 0xc5, 0x0f, 0x47, 0xe8]); // cmp ebp, eax; cmova ebp, eax
    let turn = c.bytes.len();
    c.put(&[0x48, 0x8b, 0x06, 0x4c, 0x39, 0xf0]); // mov rax, [rsi]; cmp rax, r14
    let held = c.short(0x75); // jne held
    c.put(&[0xf0, 0x4c, 0x0f, 0xb1, 0x3e]); // lock cmpxchg [rsi], r15
    let got = c.short(0x74); // je taken
    c.land(held);
    c.put(&[0xf3, 0x90, 0xff, 0xcd]); // pause; dec ebp
    c.back(0x75, turn); // jne turn
    c.land(none);
    c.go(0xe9, to.slow);
    // The title's own loop.
    c.land(asleep);
    let turn = c.bytes.len();
    c.put(&[0x4c, 0x89, 0xf0, 0xf0, 0x4c, 0x0f, 0xb1, 0x3e]); // mov rax, r14; lock cmpxchg [rsi], r15
    let got_too = c.short(0x74); // je taken
    c.go(0xe8, to.pause);
    c.put(&[0xff, 0xcd]); // dec ebp
    c.back(0x75, turn); // jne turn
    c.go(0xe9, to.slow);
    c.land(got);
    c.land(got_too);
    c.go(0xe9, to.taken);
    c.bytes
}

/// Both pops behind the flag.
fn pop_stub(at: usize, flag: usize) -> Vec<u8> {
    let mut c = Code::new(at);
    c.ask(flag);
    let asleep = c.short(0x74); // je the title's
    c.put(&POP_PAUSED);
    c.land(asleep);
    c.put(POP.bytes);
    c.bytes
}

/// A jump from `at` to `to` over `len` bytes, the rest traps.
fn jump(at: usize, to: usize, len: usize) -> Vec<u8> {
    let mut c = Code::new(at);
    c.go(0xe9, to);
    c.bytes.resize(len, 0xcc);
    c.bytes
}

/// Makes our block, its flag asleep: the block's address.
fn block(base: usize) -> Result<usize, String> {
    let at = dagger_loader::near_data(base, 2 * PAGE).map_err(|e| e.to_string())?;
    let to = Named {
        slow: base + SLOW.at,
        taken: base + TAKEN.at,
        pause: base + PAUSE.at,
        flag: at + PAGE,
    };
    let lock = lock_stub(at + LOCK_AT, to);
    let pop = pop_stub(at + POP_AT, to.flag);
    assert!(LOCK_AT + lock.len() <= POP_AT && POP_AT + pop.len() <= PAGE);
    let mut old = 0;
    // SAFETY: our zeroed block, which nothing runs or reads yet.
    unsafe {
        std::ptr::copy_nonoverlapping(lock.as_ptr(), (at + LOCK_AT) as *mut u8, lock.len());
        std::ptr::copy_nonoverlapping(pop.as_ptr(), (at + POP_AT) as *mut u8, pop.len());
        if VirtualProtect(at as *const _, PAGE, PAGE_EXECUTE_READ, &mut old) == 0 {
            return Err("our code cannot be made executable".into());
        }
        FlushInstructionCache(GetCurrentProcess(), at as *const _, PAGE);
    }
    Ok(at)
}

/// Compares `sites`, then writes over the first `len` bytes of the first a jump to `to`.
///
/// # Safety
/// As [`install`]; no branch enters those bytes but at the first, and the code at `to`
/// does what they did.
unsafe fn redirect(
    base: usize,
    size: usize,
    sites: &[&Site],
    len: usize,
    to: usize,
) -> Result<(), String> {
    // SAFETY: the caller's.
    let bad = unsafe { differing(base, size, sites) };
    if !bad.is_empty() {
        return Err(format!("the title's bytes differ: {}", bad.join("; ")));
    }
    let at = base + sites[0].at;
    // SAFETY: the caller's; `patch` compares the bytes again.
    unsafe { dagger_loader::patch(at, &sites[0].bytes[..len], &jump(at, to, len)) }
        .map_err(|e| e.to_string())
}

/// Installs the title CPU spinlock, job-queue pop, and frame-heap allocator
/// optimizations unless `DAGGER_SPIN_FIXES=0|off`.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped for the rest of the process,
/// and no title thread runs yet.
pub unsafe fn install(base: usize, size: usize) {
    let Some(start) = parse(std::env::var(SWITCH).ok().as_deref()) else {
        tracing::info!("spin fixes ({SWITCH}=0): disabled");
        return;
    };
    let ours = match block(base) {
        Ok(at) => at,
        Err(e) => {
            tracing::warn!("spin fixes ({SWITCH}): not placed: {e}");
            return;
        }
    };
    // SAFETY (each): the caller's. The image has no 32-bit branch into the spin or the pop
    // past its entry, and the short ones are their own.
    let placed = unsafe {
        [
            (
                "the lock's spin",
                redirect(
                    base,
                    size,
                    &[&SPIN, &SLOW, &TAKEN, &PAUSE],
                    SPIN.bytes.len(),
                    ours + LOCK_AT,
                ),
            ),
            (
                "the job queue's pop",
                redirect(base, size, &[&POP], POP_HEAD, ours + POP_AT),
            ),
            ("the frame heaps", frameheap::install(base, size)),
        ]
    };
    let mut ok_count = 0usize;
    for (what, done) in placed {
        match done {
            Ok(()) => ok_count += 1,
            Err(e) => tracing::warn!("spin fixes ({SWITCH}): {what} left as it is: {e}"),
        }
    }
    if ok_count > 0 {
        WORD.store(ours + PAGE, Ordering::Release);
        set_live(start == Start::On);
        tracing::info!(
            placed = ok_count,
            on = start == Start::On,
            "spin fixes ({SWITCH}=0 disables): active (TTAS lock + paused job pop + fast frameheap)"
        );
    }
}

mod frameheap {
    use super::*;

    static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
    /// What [`super::TABLES`] name, as addresses.
    static AT: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

    type Alloc = extern "system" fn(u64, u64, u64, u64, u64) -> u64;

    fn gcd(mut u: u64, mut v: u64) -> u64 {
        if u == 0 || v == 0 {
            return u | v;
        }
        let shift = (u | v).trailing_zeros();
        u >>= u.trailing_zeros();
        loop {
            v >>= v.trailing_zeros();
            if u > v {
                std::mem::swap(&mut u, &mut v);
            }
            v -= u;
            if v == 0 {
                return u << shift;
            }
        }
    }

    /// `class * caller / gcd`, wrapping as the title's `imul` and `div` do;
    /// `None` for a zero, which the title's function divides by.
    pub(super) fn lcm(class: u64, caller: u64) -> Option<u64> {
        if class == 0 || caller == 0 {
            return None;
        }
        let powers = class.is_power_of_two() && caller.is_power_of_two();
        if powers && class.trailing_zeros() + caller.trailing_zeros() < 64 {
            return Some(class.max(caller));
        }
        if class == 0x30 && caller.is_power_of_two() && caller <= 1 << 57 {
            return Some(if caller <= 16 { 0x30 } else { caller * 3 });
        }
        let lcm = class.wrapping_mul(caller) / gcd(class, caller);
        (lcm != 0).then_some(lcm)
    }

    fn rem(x: u64, align: u64) -> u64 {
        if align.is_power_of_two() {
            x & (align - 1)
        } else {
            x % align
        }
    }

    /// The title's `+0x55b0890`: the first offset from `off` whose address is aligned.
    pub(super) fn align_up(off: u64, delta: u64, align: u64) -> u64 {
        let sum = delta.wrapping_add(off);
        if rem(sum, align) == 0 {
            return off;
        }
        let over = rem(align.wrapping_add(sum).wrapping_sub(1), align);
        align.wrapping_add(off).wrapping_sub(1).wrapping_sub(over)
    }

    /// The title's `+0x55b0c00`: the last aligned offset at or below `off`.
    pub(super) fn align_down(off: u64, delta: u64, align: u64) -> u64 {
        off.wrapping_sub(rem(delta.wrapping_add(off), align))
    }

    /// Takes `size` bytes from a heap whose word is `state` (low half: the top of what
    /// was taken upwards; high half: the bottom of what was taken downwards). `None` when
    /// they do not fit, or past the signed 32-bit offsets the title compares.
    pub(super) fn bump(
        state: &AtomicU64,
        size: u32,
        down: bool,
        delta: u64,
        align: u64,
    ) -> Option<u32> {
        const MOST: u32 = i32::MAX as u32;
        if size > MOST || align == 0 || align > u64::from(MOST) {
            return None;
        }
        let mut seen = state.load(Ordering::Relaxed);
        loop {
            let (low, high) = (seen as u32, (seen >> 32) as u32);
            if high > MOST || low > high {
                return None;
            }
            let (at, next) = if down {
                let top = u64::from(high.checked_sub(size)? & 0xffff_ff80);
                let at = align_down(top, delta, align);
                // (Below zero wraps far above the top.)
                if at > top || at < u64::from(low) {
                    return None;
                }
                (at as u32, u64::from(low) | (at << 32))
            } else {
                let at = align_up(u64::from(low), delta, align);
                let end = at.checked_add(u64::from(size))?;
                if at < u64::from(low) || end > u64::from(high) {
                    return None;
                }
                (at as u32, end | (u64::from(high) << 32))
            };
            match state.compare_exchange_weak(seen, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Some(at),
                Err(now) => {
                    std::hint::spin_loop();
                    seen = now;
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn titles(size: u64, down: u64, class: u64, align: u64, heap: u64) -> u64 {
        // SAFETY: `detour` stored the function as it was before the hook could be reached.
        let title =
            unsafe { std::mem::transmute::<usize, Alloc>(ORIGINAL.load(Ordering::Acquire)) };
        title(size, down, class, align, heap)
    }

    extern "system" fn alloc(size: u64, down: u64, class: u64, align: u64, heap: u64) -> u64 {
        if !ON.load(Ordering::Relaxed) {
            return titles(size, down, class, align, heap);
        }
        let [aligns, biases, bases, buffers, states] =
            AT.each_ref().map(|t| t.load(Ordering::Relaxed));
        let (class_at, heap_at) = (class as u32 as usize, heap as u32 as usize);
        // The title's tables, indexed by the class and the heap it passes, as its function
        // reads them: sizes and heaps are its 32-bit halves.
        // SAFETY: verified static title tables inside the mapped image.
        let (of_class, bias, base, buffer, state) = unsafe {
            (
                ((aligns + class_at * 8) as *const u64).read(),
                ((biases + heap_at * 4) as *const u32).read(),
                ((bases + heap_at * 8) as *const u64).read(),
                ((buffers + heap_at * BUFFER_STRIDE) as *const u64).read(),
                AtomicU64::from_ptr((states + heap_at * 8) as *mut u64),
            )
        };
        let delta = u64::from(bias).wrapping_add(base).wrapping_sub(buffer);
        lcm(of_class, align)
            .and_then(|align| bump(state, size as u32, down as u8 != 0, delta, align))
            .map_or_else(
                || titles(size, down, class, align, heap),
                |offset| u64::from(offset).wrapping_add(base),
            )
    }

    /// Where the `lea` of `site` points, from the image's start.
    pub(super) fn named(site: &Site) -> usize {
        let rel = i32::from_le_bytes(site.bytes[3..7].try_into().expect("four bytes"));
        (site.at + 7).wrapping_add_signed(rel as isize)
    }

    /// # Safety
    /// As [`super::install`].
    pub(super) unsafe fn install(base: usize, size: usize) -> Result<(), String> {
        let sites: Vec<&Site> = std::iter::once(&HEAP).chain(&TABLES).collect();
        // SAFETY: the caller's.
        let bad = unsafe { differing(base, size, &sites) };
        if !bad.is_empty() {
            return Err(format!("the title's bytes differ: {}", bad.join("; ")));
        }
        for (at, site) in AT.iter().zip(&TABLES) {
            at.store(base + named(site), Ordering::Relaxed);
        }
        let hook = alloc as *const () as usize;
        // SAFETY: whole instructions with no relative operand, compared above; `alloc` has the
        // function's five arguments; nothing runs the title yet.
        unsafe { dagger_loader::detour(base + HEAP.at, HEAP.bytes, &[], hook, &ORIGINAL) }
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    use super::frameheap::{align_down, align_up, bump, lcm, named};
    use super::*;

    struct Room(usize);

    impl Room {
        fn new(len: usize) -> Self {
            let kind = MEM_COMMIT | MEM_RESERVE;
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, kind, PAGE_EXECUTE_READWRITE) };
            assert!(!at.is_null());
            Self(at as usize)
        }

        fn put(&self, at: usize, bytes: &[u8]) {
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.0 + at) as *mut u8, bytes.len())
            };
        }

        fn get(&self, at: usize, len: usize) -> Vec<u8> {
            unsafe { std::slice::from_raw_parts((self.0 + at) as *const u8, len) }.to_vec()
        }
    }

    impl Drop for Room {
        fn drop(&mut self) {
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    const FLAG: usize = 0x1000;

    fn lock(on: bool) -> Room {
        let room = Room::new(0x2000);
        let to = Named {
            slow: room.0 + 0x200,
            taken: room.0 + 0x210,
            pause: room.0 + 0x220,
            flag: room.0 + FLAG,
        };
        room.put(0, &lock_stub(room.0, to));
        room.put(0x200, &[0xb8, 1, 0, 0, 0, 0xc3]); // mov eax, 1; ret
        room.put(0x210, &[0xb8, 2, 0, 0, 0, 0xc3]);
        room.put(0x220, PAUSE.bytes);
        room.put(FLAG, &[u8::from(on)]);
        room
    }

    fn spin(stub: &Room, lock: &AtomicU64, want: u64, turns: u32) -> (u64, u32) {
        let (way, left): (u64, u64);
        unsafe {
            std::arch::asm!(
                "push rbp",
                "mov ebp, ecx",
                "call rdx",
                "mov rcx, rbp",
                "pop rbp",
                in("rdx") stub.0,
                inout("rcx") u64::from(turns) => left,
                in("rsi") lock.as_ptr(),
                in("r15") want,
                out("rax") way,
                out("r14") _,
            );
        }
        (way, left as u32)
    }

    const HELD: u64 = 9 << 32 | 1;
    const WANT: u64 = 7 << 32 | 1;

    #[test]
    fn should_take_a_free_lock_at_once() {
        for on in [false, true] {
            let lock_word = AtomicU64::new(FREE);
            assert_eq!(spin(&lock(on), &lock_word, WANT, 1000), (2, 1000), "on {on}");
            assert_eq!(lock_word.load(Ordering::Relaxed), WANT);
        }
    }

    #[test]
    fn should_go_to_the_title_s_wait_when_the_turns_run_out() {
        for on in [false, true] {
            let stub = lock(on);
            let lock_word = AtomicU64::new(HELD);
            for turns in [0, 1, 1000, SPIN_CAP, 100_000] {
                assert_eq!(spin(&stub, &lock_word, WANT, turns), (1, 0), "on {on}, {turns} turns");
                assert_eq!(lock_word.load(Ordering::Relaxed), HELD);
            }
        }
    }

    #[test]
    fn should_let_one_thread_at_a_time_in() {
        for on in [false, true] {
            let stub = Arc::new(lock(on));
            let lock_word = Arc::new(AtomicU64::new(FREE));
            let count = Arc::new(AtomicU64::new(0));
            let threads: Vec<_> = (1..=4u64)
                .map(|id| {
                    let (stub, lock_word, count) = (stub.clone(), lock_word.clone(), count.clone());
                    std::thread::spawn(move || {
                        for _ in 0..5000 {
                            while spin(&stub, &lock_word, id << 32 | 1, 1000).0 != 2 {
                                std::thread::yield_now();
                            }
                            let seen = count.load(Ordering::Relaxed);
                            count.store(seen + 1, Ordering::Relaxed);
                            lock_word.store(FREE, Ordering::Release);
                        }
                    })
                })
                .collect();
            threads.into_iter().for_each(|t| t.join().unwrap());
            assert_eq!(count.load(Ordering::Relaxed), 20_000, "on {on}");
        }
    }

    #[test]
    fn should_replace_the_spin_phase_the_title_has() {
        let spin = SPIN.bytes;
        assert_eq!(SPIN.at + spin.len(), SLOW.at);
        assert_eq!(SPIN.at + 4 + spin[3] as usize, SLOW.at);
        assert_eq!(SPIN.at + 24 + spin[23] as usize, TAKEN.at);
        let call = i32::from_le_bytes(spin[25..29].try_into().unwrap());
        assert_eq!((SPIN.at + 29).wrapping_add_signed(call as isize), PAUSE.at);
        assert_eq!(33 + spin[32] as i8 as isize, 14);
    }

    struct Queue(Box<[u64]>);

    impl Queue {
        fn new() -> Self {
            let queue = Self(vec![0u64; 0x2008 / 8 + 2048].into_boxed_slice());
            for i in 0..2048 {
                queue.word(8 + i * 4).store(i as u32, Ordering::Relaxed);
            }
            queue
        }

        fn word(&self, at: usize) -> &AtomicU32 {
            unsafe { AtomicU32::from_ptr((self.0.as_ptr() as *mut u8).add(at).cast()) }
        }

        fn push(&self, position: u32, item: u64) {
            let i = (position & 0x7ff) as usize;
            let items = self.0[0x2008 / 8..].as_ptr();
            unsafe { AtomicU64::from_ptr(items.add(i).cast_mut()) }.store(item, Ordering::Relaxed);
            self.word(8 + i * 4).store(position + 1, Ordering::Release);
        }

        fn pop(&self, code: &Room) -> u64 {
            let pop =
                unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(code.0) };
            pop(self.0.as_ptr() as usize)
        }
    }

    fn pop(on: bool) -> Room {
        let room = Room::new(0x2000);
        room.put(0, &pop_stub(room.0, room.0 + FLAG));
        room.put(FLAG, &[u8::from(on)]);
        room
    }

    #[test]
    fn should_pop_what_the_title_s_pop_does() {
        let title = Room::new(0x1000);
        title.put(0, POP.bytes);
        for on in [false, true] {
            let ours = pop(on);
            let (a, b) = (Queue::new(), Queue::new());
            assert_eq!((a.pop(&title), b.pop(&ours)), (0, 0), "empty");
            let mut position = 0;
            for round in 0..3000u64 {
                for _ in 0..round % 5 {
                    a.push(position, round * 31 + 1);
                    b.push(position, round * 31 + 1);
                    position += 1;
                }
                for _ in 0..round % 3 + 1 {
                    assert_eq!(a.pop(&title), b.pop(&ours), "on {on}, round {round}");
                }
            }
            assert_eq!(
                a.word(4).load(Ordering::Relaxed),
                b.word(4).load(Ordering::Relaxed)
            );
        }
    }

    #[test]
    fn should_pop_every_item_once_from_many_threads() {
        for on in [false, true] {
            let (code, queue) = (Arc::new(pop(on)), Arc::new(Queue::new()));
            for position in 0..2000 {
                queue.push(position, u64::from(position) + 1);
            }
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    let (code, queue) = (code.clone(), queue.clone());
                    std::thread::spawn(move || {
                        std::iter::from_fn(|| Some(queue.pop(&code)).filter(|&i| i != 0))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            let mut all: Vec<u64> = threads
                .into_iter()
                .flat_map(|t| t.join().unwrap())
                .collect();
            all.sort_unstable();
            assert_eq!(all, (1..=2000).collect::<Vec<_>>(), "on {on}");
        }
    }

    #[test]
    fn should_change_only_where_the_pop_s_retries_go() {
        let title = POP.bytes;
        assert_eq!(POP_PAUSED[..0x27], title[..0x27]);
        assert_eq!(POP_PAUSED[0x28..0x3c], title[0x28..0x3c]);
        let to = |code: &[u8], at: usize| (at as isize + 2 + code[at + 1] as i8 as isize) as usize;
        assert_eq!((to(title, 0x26), to(&POP_PAUSED, 0x26)), (0x03, 0x42));
        assert_eq!((to(&POP_PAUSED, 0x1a), to(&POP_PAUSED, 0x3c)), (0x3c, 0x46));
        assert_eq!((to(&POP_PAUSED, 0x40), to(&POP_PAUSED, 0x44)), (0x00, 0x03));
        assert_eq!(
            title[..POP_HEAD],
            [0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2]
        );
    }

    #[test]
    fn should_find_the_title_s_alignment_without_a_division() {
        fn gcd(a: u64, b: u64) -> u64 {
            if b == 0 { a } else { gcd(b, a % b) }
        }
        let aligns = [
            1u64, 2, 4, 8, 16, 0x20, 0x30, 0x40, 0x60, 0x80, 0xc0, 0x100, 0x1000, 3, 5, 7, 12,
            1 << 40, 1 << 57,
        ];
        for class in aligns {
            for caller in aligns {
                let want = Some(class.wrapping_mul(caller) / gcd(class, caller)).filter(|&l| l != 0);
                assert_eq!(lcm(class, caller), want, "{class:#x} {caller:#x}");
            }
            assert_eq!((lcm(class, 0), lcm(0, class)), (None, None));
        }
    }

    #[test]
    fn should_align_as_the_title_s_leaves() {
        let leaves = Room::new(0x1000);
        leaves.put(
            0,
            &[
                0x49, 0x89, 0xd1, 0x31, 0xd2, 0x49, 0x01, 0xc9, 0x4c, 0x89, 0xc8, 0x49, 0xf7, 0xf0,
                0x48, 0x85, 0xd2, 0x75, 0x04, 0x48, 0x89, 0xc8, 0xc3, 0x4b, 0x8d, 0x44, 0x08, 0xff,
                0x31, 0xd2, 0x49, 0x8d, 0x4c, 0x08, 0xff, 0x49, 0xf7, 0xf0, 0x48, 0x29, 0xd1, 0x48,
                0x89, 0xc8, 0xc3,
            ],
        );
        leaves.put(
            0x40,
            &[
                0x48, 0x8d, 0x04, 0x0a, 0x31, 0xd2, 0x49, 0xf7, 0xf0, 0x48, 0x29, 0xd1, 0x48, 0x89,
                0xc8, 0xc3,
            ],
        );
        type Leaf = extern "system" fn(u64, u64, u64) -> u64;
        let [up, down] =
            [0, 0x40].map(|at| unsafe { std::mem::transmute::<usize, Leaf>(leaves.0 + at) });
        for align in [1u64, 0x10, 0x30, 0x60, 0x100, 7] {
            for off in (0..5000u64).step_by(37) {
                for delta in [0u64, 0x10, 0x18, 0x7fff_0040, u64::MAX - 0x20] {
                    assert_eq!(align_up(off, delta, align), up(off, delta, align));
                    assert_eq!(align_down(off, delta, align), down(off, delta, align));
                }
            }
        }
    }

    #[test]
    fn should_take_from_both_ends_until_they_meet() {
        let state = AtomicU64::new(0x1000 << 32);
        assert_eq!(bump(&state, 0x10, false, 0, 0x10), Some(0));
        assert_eq!(bump(&state, 0x10, false, 0, 0x100), Some(0x100));
        assert_eq!(bump(&state, 0x40, true, 0, 0x10), Some(0xf80));
        let word = 0xf80 << 32 | 0x110;
        assert_eq!(state.load(Ordering::Relaxed), word);
        for (size, align) in [(0x2000, 0x10), (i32::MAX as u32, 1), (u32::MAX, 1), (1, 0)] {
            for down in [false, true] {
                assert_eq!(bump(&state, size, down, 0, align), None, "{size:#x} {align} {down}");
            }
        }
        assert_eq!(bump(&AtomicU64::new(0x80 << 32), 0, true, 1, 0x100), None);
        assert_eq!(state.load(Ordering::Relaxed), word, "a refusal writes nothing");
        let far = AtomicU64::new(0x7fff_ff00 << 32 | 0x7fff_fe00);
        assert_eq!(bump(&far, 0x200, false, 0, 0x10), None);
        assert_eq!(bump(&far, 0x200, true, 0, 0x10), None);
        assert_eq!(bump(&far, 0x100, false, 0, 0x10), Some(0x7fff_fe00));
    }

    #[test]
    fn should_never_hand_a_byte_out_twice() {
        let state = Arc::new(AtomicU64::new(0x10_0000 << 32));
        let threads: Vec<_> = (0..4)
            .map(|n| {
                let state = state.clone();
                std::thread::spawn(move || {
                    (0..2000)
                        .filter_map(|_| bump(&state, 0x30, n % 2 == 1, 0, 0x10))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<_> = threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();
        all.sort_unstable();
        assert_eq!(all.len(), 8000);
        assert!(all.windows(2).all(|pair| pair[0] + 0x30 <= pair[1]));
    }

    #[test]
    fn should_read_the_tables_the_allocator_names() {
        let tables = [0x620_85c0, 0x77a_e2a0, 0x77a_e310, 0x77a_e1d0, 0x77a_e340];
        assert_eq!(TABLES.each_ref().map(named), tables);
    }

    #[test]
    fn default_on_with_opt_out_and_live() {
        assert_eq!(parse(None), Some(Start::On));
        assert_eq!(parse(Some("")), Some(Start::On));
        assert_eq!(parse(Some("1")), Some(Start::On));
        assert_eq!(parse(Some(" live ")), Some(Start::Asleep));
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("off")), None);
        assert_eq!(parse(Some("FALSE")), None);
    }

    #[test]
    fn should_leave_a_site_that_differs_and_write_only_its_own_bytes() {
        let image = Room::new(POP.at + 0x100);
        image.put(POP.at, POP.bytes);
        image.put(SPIN.at, SPIN.bytes);
        let (base, size) = (image.0, POP.at + 0x100);
        let ours = block(base).unwrap();
        let lock = unsafe {
            redirect(base, size, &[&SPIN, &SLOW], SPIN.bytes.len(), ours + LOCK_AT)
        };
        assert!(lock.unwrap_err().contains("the lock's wait"));
        assert_eq!(image.get(SPIN.at, SPIN.bytes.len()), SPIN.bytes);
        unsafe { redirect(base, size, &[&POP], POP_HEAD, ours + POP_AT) }.unwrap();
        assert_eq!(image.get(POP.at + POP_HEAD, 80 - POP_HEAD), POP.bytes[POP_HEAD..]);
        let entry = std::mem::ManuallyDrop::new(Room(base + POP.at));
        let queue = Queue::new();
        queue.push(0, 41);
        queue.push(1, 42);
        assert_eq!(queue.pop(&entry), 41);
        unsafe { AtomicU32::from_ptr((ours + PAGE) as *mut u32) }.store(1, Ordering::Relaxed);
        assert_eq!((queue.pop(&entry), queue.pop(&entry)), (42, 0));
        assert!(unsafe { redirect(base, size, &[&POP], POP_HEAD, ours) }.is_err(), "never twice");
    }
}
