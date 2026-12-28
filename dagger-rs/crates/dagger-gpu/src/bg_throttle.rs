//! In-world driver shader-compiler thread throttler (`DAGGER_THROTTLE_D3D_BG`).
//!
//! NVIDIA's `D3D Background Thread` pool (`nvgpucomp64.dll`) and AMD's
//! `amdxc64.dll` compiler workers can preempt `dagger-list-*`, `dagger-relay`,
//! and Submit threads on 6C/12T CPUs after entering the world, causing
//! frame-time spikes (`prep_ms` / `prep_send_ms` hitches).
//!
//! Safety invariants:
//! 1. Never throttles during menu / startup pipeline warmup (`warmup_done` and
//!    `in_world_frames >= 120` with `draws > 100`), nor while pipeline workers
//!    are actively compiling (`crate::pipeline::make::busy()`).
//! 2. Matches ONLY driver shader-compiler threads by thread description
//!    (`D3D Background`, `ShaderComp`, `nvgpucomp`) or Win32 start address
//!    inside `nvgpucomp64.dll` / `amdxc64.dll`. Explicitly NEVER touches
//!    `nvwgf2umx.dll`, `d3d12core.dll`, `dxgi.dll`, or any `dagger-*` thread.
//! 3. Lowers priority to `THREAD_PRIORITY_BELOW_NORMAL` (-1) only (never IDLE
//!    or LOWEST) and pins `"D3D Background Thread"` to the last physical core
//!    pair so late on-demand PSO compiles never suffer priority-inversion stalls.
//! 4. Kill-switch: `DAGGER_THROTTLE_D3D_BG=0` disables completely.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{OnceLock, mpsc};
use std::time::Instant;

/// Minimum in-world frames (`draws > 100`) before throttling starts.
pub(crate) const MIN_IN_WORLD_FRAMES: u64 = 120;
/// Minimum draw count in a frame for it to count as an in-world frame.
pub(crate) const MIN_IN_WORLD_DRAWS: u64 = 100;
/// Sweep interval once in-world (milliseconds).
const SWEEP_INTERVAL_MS: u64 = 10_000;

static SWEEPS: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
static WARMUP_DONE: AtomicBool = AtomicBool::new(false);
static IN_WORLD_FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_DRAWN: AtomicU64 = AtomicU64::new(0);
static THROTTLED_ONCE: AtomicBool = AtomicBool::new(false);

/// Returns whether `DAGGER_THROTTLE_D3D_BG` is enabled (default ON).
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_enabled(std::env::var("DAGGER_THROTTLE_D3D_BG").ok().as_deref()))
}

fn parse_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| {
        let v = v.trim();
        v == "0"
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("no")
    })
}

/// Signals that startup/preload pipeline warmup has finished.
pub(crate) fn mark_warmup_done() {
    // Called from pipeline warmup completion; thread creation stays off Present.
    if enabled() {
        SWEEPS.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(1);
            match std::thread::Builder::new()
                .name("dagger-driver-scan".into())
                .spawn(move || scan_loop(rx))
            {
                Ok(_) => Some(tx),
                Err(error) => {
                    tracing::warn!(%error, "driver thread scans disabled: worker unavailable");
                    None
                }
            }
        });
        WARMUP_DONE.store(true, Ordering::Release);
    }
}

fn scan_loop(rx: mpsc::Receiver<()>) {
    while rx.recv().is_ok() {
        // Never contend with active pipeline compilation bursts.
        if crate::pipeline::make::busy() {
            continue;
        }
        let start = Instant::now();
        let newly_throttled = sweep_priorities();
        let priorities = start.elapsed();
        let newly_pinned = crate::driverthreads::sweep_and_pin();
        let elapsed = start.elapsed();
        if newly_throttled > 0 || newly_pinned > 0 {
            tracing::debug!(
                newly_throttled,
                newly_pinned,
                priority_ms = priorities.as_millis() as u64,
                pin_ms = (elapsed - priorities).as_millis() as u64,
                "driver thread scan completed in background"
            );
        }
    }
}

fn request_scan(tx: &mpsc::SyncSender<()>, last: &AtomicU64, now_ms: u64) {
    // Zero is the initial sentinel. Coalesce slow sweeps and never wait on the worker.
    let stamp = now_ms.saturating_add(1);
    let prev = last.load(Ordering::Relaxed);
    if (prev == 0 || stamp.saturating_sub(prev) >= SWEEP_INTERVAL_MS)
        && last
            .compare_exchange(prev, stamp, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let _ = tx.try_send(());
    }
}

/// Pure helper: decides if a thread description identifies a driver shader compiler thread.
#[inline]
pub(crate) fn description_matches(desc: &str) -> bool {
    let lower = desc.to_ascii_lowercase();
    if lower.starts_with("dagger-") {
        return false;
    }
    lower.contains("d3d background")
        || lower.contains("shadercomp")
        || lower.contains("nvgpucomp")
}

/// Pure helper: decides if a module filename (case-insensitive) is an allowed
/// driver shader-compiler module. Explicitly rejects `nvwgf2umx.dll`,
/// `d3d12core.dll`, `dxgi.dll`, and anything else.
#[inline]
pub(crate) fn module_is_compiler(module_path: &str) -> Option<&'static str> {
    let file = module_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(module_path)
        .to_ascii_lowercase();
    match file.as_str() {
        "nvgpucomp64.dll" => Some("nvgpucomp64.dll"),
        "amdxc64.dll" => Some("amdxc64.dll"),
        _ => None,
    }
}

/// Pure helper: checks whether throttling is allowed to run for the current frame state.
#[inline]
pub(crate) fn ready_to_throttle(warmup_done: bool, in_world_frames: u64) -> bool {
    warmup_done && in_world_frames >= MIN_IN_WORLD_FRAMES
}

/// Called once per `Host::present`.
pub(crate) fn tick_present() {
    if !enabled() {
        return;
    }
    let warmup_done = WARMUP_DONE.load(Ordering::Acquire);
    if !warmup_done {
        return;
    }
    let mut frames = IN_WORLD_FRAMES.load(Ordering::Relaxed);
    if frames < MIN_IN_WORLD_FRAMES {
        let now_drawn = crate::draw::drawn();
        let prev_drawn = LAST_DRAWN.swap(now_drawn, Ordering::Relaxed);
        let draws = now_drawn.saturating_sub(prev_drawn);
        if draws > MIN_IN_WORLD_DRAWS {
            frames = IN_WORLD_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        }
        if !ready_to_throttle(warmup_done, frames) {
            return;
        }
    }
    static START: OnceLock<Instant> = OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    if let Some(Some(tx)) = SWEEPS.get() {
        request_scan(
            tx,
            &LAST,
            START.get_or_init(Instant::now).elapsed().as_millis() as u64,
        );
    }
}

fn sweep_priorities() -> usize {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        use std::collections::HashSet;
        use std::ffi::c_void;
        use std::sync::Mutex;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
            Thread32Next,
        };
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
        };

        #[link(name = "ntdll", kind = "raw-dylib")]
        unsafe extern "system" {
            fn NtQueryInformationThread(
                thread: *mut c_void,
                class: u32,
                info: *mut c_void,
                len: u32,
                ret_len: *mut u32,
            ) -> i32;
        }

        #[link(name = "kernelbase", kind = "raw-dylib")]
        unsafe extern "system" {
            fn GetThreadDescription(thread: *mut c_void, description: *mut *mut u16) -> i32;
        }

        static SEEN: OnceLock<Mutex<(HashSet<u32>, HashSet<u32>)>> = OnceLock::new();

        let me = unsafe { GetCurrentProcessId() };
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return 0;
        }

        let mut tids: Vec<u32> = Vec::with_capacity(64);
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        if unsafe { Thread32First(snap, &mut entry) } != 0 {
            loop {
                if entry.th32OwnerProcessID == me && entry.th32ThreadID != 0 {
                    tids.push(entry.th32ThreadID);
                }
                entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
                if unsafe { Thread32Next(snap, &mut entry) } == 0 {
                    break;
                }
            }
        }
        unsafe { CloseHandle(snap) };

        let state = SEEN.get_or_init(|| Mutex::new((HashSet::new(), HashSet::new())));
        let Ok(mut guard) = state.try_lock() else {
            return 0;
        };
        let (throttled, skipped) = &mut *guard;
        if skipped.len() > 4096 {
            skipped.clear();
        }

        const THREAD_QUERY_SET_WIN32_START_ADDRESS: u32 = 9;
        let mut newly_throttled = 0usize;
        let mut labels: Vec<String> = Vec::new();
        let mut name_buf = [0u16; 512];

        for tid in tids {
            if throttled.contains(&tid) || skipped.contains(&tid) {
                continue;
            }
            let h = unsafe {
                OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION,
                    0,
                    tid,
                )
            };
            if h.is_null() {
                skipped.insert(tid);
                continue;
            }

            let mut matched_label: Option<String> = None;
            let mut is_ours = false;

            let mut desc_ptr: *mut u16 = std::ptr::null_mut();
            if unsafe { GetThreadDescription(h, &mut desc_ptr) } >= 0 && !desc_ptr.is_null() {
                let mut len = 0usize;
                unsafe {
                    while len < 256 && *desc_ptr.add(len) != 0 {
                        len += 1;
                    }
                    let desc = String::from_utf16_lossy(std::slice::from_raw_parts(desc_ptr, len));
                    LocalFree(desc_ptr.cast());
                    if desc.to_ascii_lowercase().starts_with("dagger-") {
                        is_ours = true;
                    } else if description_matches(&desc) {
                        matched_label = Some(desc);
                    }
                }
            }

            if !is_ours && matched_label.is_none() {
                let mut start_addr = 0usize;
                let st = unsafe {
                    NtQueryInformationThread(
                        h,
                        THREAD_QUERY_SET_WIN32_START_ADDRESS,
                        (&raw mut start_addr).cast(),
                        std::mem::size_of::<usize>() as u32,
                        std::ptr::null_mut(),
                    )
                };
                if st >= 0 && start_addr != 0 {
                    let mut module = std::ptr::null_mut();
                    let ok = unsafe {
                        GetModuleHandleExW(
                            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                                | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                            start_addr as *const u16,
                            &mut module,
                        )
                    };
                    if ok != 0 && !module.is_null() {
                        let written = unsafe {
                            GetModuleFileNameW(module, name_buf.as_mut_ptr(), name_buf.len() as u32)
                        } as usize;
                        if written > 0 && written < name_buf.len() {
                            let path = String::from_utf16_lossy(&name_buf[..written]);
                            if let Some(m) = module_is_compiler(&path) {
                                matched_label = Some(m.to_owned());
                            }
                        }
                    }
                }
            }

            if let Some(label) = matched_label {
                if unsafe { SetThreadPriority(h, THREAD_PRIORITY_BELOW_NORMAL) } != 0 {
                    throttled.insert(tid);
                    newly_throttled += 1;
                    if labels.len() < 8 && !labels.contains(&label) {
                        labels.push(label);
                    }
                }
            } else {
                skipped.insert(tid);
            }
            unsafe { CloseHandle(h) };
        }

        if newly_throttled > 0 && !THROTTLED_ONCE.swap(true, Ordering::Relaxed) {
            tracing::info!(
                count = newly_throttled,
                matched = ?labels,
                priority = THREAD_PRIORITY_BELOW_NORMAL,
                "driver shader compiler threads throttled in-world (DAGGER_THROTTLE_D3D_BG=0 disables)"
            );
        }
        newly_throttled
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_on_with_clean_opt_out() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("on")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some(" off ")));
        assert!(!parse_enabled(Some("FALSE")));
    }

    #[test]
    fn matches_only_driver_compiler_descriptions_and_modules() {
        assert!(description_matches("D3D Background Thread 0"));
        assert!(description_matches("ShaderCompWorker"));
        assert!(description_matches("nvgpucomp_worker"));
        assert!(!description_matches("dagger-list-0"));
        assert!(!description_matches("dagger-D3D Background"));
        assert!(!description_matches("Main Thread"));

        assert_eq!(
            module_is_compiler(r"C:\Windows\System32\DriverStore\nvgpucomp64.dll"),
            Some("nvgpucomp64.dll")
        );
        assert_eq!(
            module_is_compiler(r"C:\Windows\System32\DriverStore\amdxc64.dll"),
            Some("amdxc64.dll")
        );
        assert_eq!(module_is_compiler(r"C:\Windows\System32\nvwgf2umx.dll"), None);
        assert_eq!(module_is_compiler(r"C:\Windows\System32\d3d12core.dll"), None);
        assert_eq!(module_is_compiler(r"C:\Windows\System32\dxgi.dll"), None);
    }

    #[test]
    fn scan_requests_are_rate_limited_and_coalesced() {
        let (tx, rx) = mpsc::sync_channel(1);
        let last = AtomicU64::new(0);
        request_scan(&tx, &last, 0);
        rx.try_recv().unwrap();
        request_scan(&tx, &last, SWEEP_INTERVAL_MS - 1);
        assert!(rx.try_recv().is_err());
        request_scan(&tx, &last, SWEEP_INTERVAL_MS);
        request_scan(&tx, &last, 2 * SWEEP_INTERVAL_MS);
        rx.try_recv().unwrap();
        assert!(rx.try_recv().is_err());
        request_scan(&tx, &last, 3 * SWEEP_INTERVAL_MS);
        rx.try_recv().unwrap();
    }

    #[test]
    fn warmup_guard_blocks_early_throttling() {
        assert!(!ready_to_throttle(false, 500));
        assert!(!ready_to_throttle(true, 0));
        assert!(!ready_to_throttle(true, MIN_IN_WORLD_FRAMES - 1));
        assert!(ready_to_throttle(true, MIN_IN_WORLD_FRAMES));
    }
}
