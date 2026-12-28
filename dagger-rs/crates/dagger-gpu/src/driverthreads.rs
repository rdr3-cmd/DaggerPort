//! Pins `"D3D Background Thread"` pools to `bg_mask` (or the last physical core
//! pair on uniform `>= 8` LP CPUs) at `THREAD_PRIORITY_BELOW_NORMAL`,
//! complementing `bg_throttle.rs` and `SetBackgroundProcessingMode(DISABLE)`.
//!
//! Uses `THREAD_PRIORITY_BELOW_NORMAL` (never `LOWEST` / `IDLE`) on a dedicated
//! core pair so late on-demand PSO compiles never hit priority-inversion stalls
//! while preventing driver background work from preempting `dagger-list-*`,
//! `dagger-relay`, `dagger-land`, and submit threads.

use std::sync::atomic::{AtomicUsize, Ordering};

static BG_MASK: AtomicUsize = AtomicUsize::new(0);

#[allow(dead_code)]
pub fn set_bg_mask(mask: usize) {
    BG_MASK.store(mask, Ordering::Release);
}

pub(crate) fn bg_mask() -> usize {
    BG_MASK.load(Ordering::Acquire)
}

/// Computes the fallback background affinity mask (last physical core pair)
/// when `allowed` has at least 8 logical processors.
pub(crate) fn fallback_bg_mask(allowed: usize) -> usize {
    if allowed.count_ones() < 8 {
        return 0;
    }
    let highest = 63u32 - (allowed as u64).leading_zeros();
    let pair = if highest >= 1 {
        (1usize << highest) | (1usize << (highest - 1))
    } else {
        1usize << highest
    };
    allowed & pair
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) fn sweep_and_pin() -> usize {
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetProcessAffinityMask, OpenThread,
        SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
    };

    #[link(name = "kernelbase", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetThreadDescription(thread: *mut c_void, desc: *mut *mut u16) -> i32;
    }

    static SEEN: Mutex<Option<HashSet<u32>>> = Mutex::new(None);
    let mut state = SEEN.lock().unwrap_or_else(|e| e.into_inner());

    let mut mask = bg_mask();
    if mask == 0 {
        let mut allowed = 0usize;
        let mut system = 0usize;
        if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) } != 0 {
            mask = fallback_bg_mask(allowed);
        }
    }
    if mask == 0 {
        return 0;
    }

    let pid = unsafe { GetCurrentProcessId() };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return 0;
    }
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let seen = state.get_or_insert_with(HashSet::new);
    let mut pinned = 0usize;
    if unsafe { Thread32First(snap, &mut entry) } != 0 {
        loop {
            if entry.th32OwnerProcessID == pid && !seen.contains(&entry.th32ThreadID) {
                let h = unsafe {
                    OpenThread(
                        THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_INFORMATION,
                        0,
                        entry.th32ThreadID,
                    )
                };
                if !h.is_null() {
                    let mut desc_ptr: *mut u16 = std::ptr::null_mut();
                    let hr = unsafe { GetThreadDescription(h, &mut desc_ptr) };
                    if hr >= 0 && !desc_ptr.is_null() {
                        let mut len = 0usize;
                        while len < 256 && unsafe { *desc_ptr.add(len) } != 0 {
                            len += 1;
                        }
                        let desc = String::from_utf16_lossy(unsafe {
                            std::slice::from_raw_parts(desc_ptr, len)
                        });
                        unsafe {
                            LocalFree(desc_ptr.cast());
                        }
                        if desc.contains("D3D Background Thread") {
                            unsafe {
                                let _ = SetThreadAffinityMask(h, mask);
                                let _ = SetThreadPriority(h, THREAD_PRIORITY_BELOW_NORMAL);
                            }
                            seen.insert(entry.th32ThreadID);
                            pinned += 1;
                        }
                    }
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }
            }
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            if unsafe { Thread32Next(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    pinned
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(crate) fn sweep_and_pin() -> usize {
    0
}

#[cfg(test)]
mod tests {
    use super::fallback_bg_mask;

    #[test]
    fn picks_last_physical_pair_on_12_lp_cpu() {
        // 6C/12T (e.g. i5-12400): mask 0x0FFF -> LPs 10 and 11 (0x0C00).
        assert_eq!(fallback_bg_mask(0x0FFF), (1 << 11) | (1 << 10));
        // 4C/8T: mask 0x00FF -> LPs 6 and 7 (0x00C0).
        assert_eq!(fallback_bg_mask(0x00FF), (1 << 7) | (1 << 6));
        // < 8 LPs: disabled (0).
        assert_eq!(fallback_bg_mask(0x003F), 0);
    }
}
