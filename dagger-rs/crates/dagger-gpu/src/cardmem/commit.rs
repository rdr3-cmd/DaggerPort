//! OS / D3D12 `E_OUTOFMEMORY` & `ERROR_COMMITMENT_LIMIT` emergency reclaim + single retry
//! (`DAGGER_COMMIT_GIVE_BACK`, default ON).
//!
//! When D3D12 refuses a heap or committed resource allocation due to transient
//! VRAM or Windows commit exhaustion, runs a single re-entrancy-safe synchronous
//! reclaim pass (dropping empty pooled card/upload heaps and kept mip caches)
//! and retries the allocation strictly once.

use std::cell::Cell;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::HRESULT;

/// `E_OUTOFMEMORY` (`0x8007000E`).
const HR_E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_NOT_ENOUGH_MEMORY = 8)` (`0x80070008`).
const HR_NOT_ENOUGH_MEMORY: i32 = 0x8007_0008_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_COMMITMENT_LIMIT = 1455)` (`0x800705AF`).
const HR_COMMITMENT_LIMIT: i32 = 0x8007_05AF_u32 as i32;

pub(crate) fn parse_give_back_enabled(value: Option<&OsStr>) -> bool {
    let Some(v) = value else { return true };
    !matches!(
        v.to_string_lossy().trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

pub(crate) fn give_back_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_give_back_enabled(std::env::var_os("DAGGER_COMMIT_GIVE_BACK").as_deref());
        tracing::info!(
            on,
            "card memory: OS/D3D12 OOM reclaim + single retry {} (DAGGER_COMMIT_GIVE_BACK)",
            if on { "on" } else { "off" }
        );
        on
    })
}

/// Returns true only for OS/D3D12 out-of-memory or commit-limit refusals
/// (never for `DXGI_ERROR_DEVICE_REMOVED` or invalid arguments).
#[inline]
pub(crate) fn is_oom_hresult(hr: HRESULT) -> bool {
    matches!(hr.0, HR_E_OUTOFMEMORY | HR_NOT_ENOUGH_MEMORY | HR_COMMITMENT_LIMIT)
}

thread_local! {
    static GIVING: Cell<bool> = const { Cell::new(false) };
}

struct GivingGuard;

impl GivingGuard {
    fn try_enter() -> Option<Self> {
        GIVING.with(|g| {
            if g.get() {
                None
            } else {
                g.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for GivingGuard {
    fn drop(&mut self) {
        GIVING.with(|g| g.set(false));
    }
}

static COMMIT_REFUSED: AtomicU64 = AtomicU64::new(0);
static COMMIT_RECOVERED: AtomicU64 = AtomicU64::new(0);
static COMMIT_REFUSED_AGAIN: AtomicU64 = AtomicU64::new(0);
static COMMIT_RECLAIMED_BYTES: AtomicU64 = AtomicU64::new(0);

fn log_allowed() -> bool {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

/// Runs one lock-safe synchronous emergency reclaim pass.
/// Callers must NOT hold internal pool mutexes (`POOLS`, `MIPS`) across this call.
pub(crate) fn reclaim_emergency() -> u64 {
    let Some(_guard) = GivingGuard::try_enter() else {
        return 0;
    };
    let mut reclaimed = 0u64;
    reclaimed = reclaimed.saturating_add(crate::heaps::drain_empty_heaps());
    reclaimed = reclaimed.saturating_add(crate::mips::trim_kept_now());
    reclaimed
}

/// Runs `attempt` and, on an OOM/commit refusal when `enabled` is true, runs
/// `reclaim` once and retries `attempt` strictly once.
pub(crate) fn retry_once_with<T, E>(
    enabled: bool,
    what: &str,
    bytes: u64,
    is_oom: impl Fn(&E) -> bool,
    reclaim: impl FnOnce() -> u64,
    mut attempt: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let err = match attempt() {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };
    if !is_oom(&err) {
        return Err(err);
    }
    COMMIT_REFUSED.fetch_add(1, Ordering::Relaxed);
    if !enabled || GIVING.with(Cell::get) {
        return Err(err);
    }
    let reclaimed = reclaim();
    match attempt() {
        Ok(v) => {
            COMMIT_RECOVERED.fetch_add(1, Ordering::Relaxed);
            COMMIT_RECLAIMED_BYTES.fetch_add(reclaimed, Ordering::Relaxed);
            if log_allowed() {
                tracing::warn!(
                    what,
                    requested_mb = bytes >> 20,
                    reclaimed_mb = reclaimed >> 20,
                    "card memory: recovered from OOM/commit refusal after emergency reclaim"
                );
            }
            Ok(v)
        }
        Err(e2) => {
            COMMIT_REFUSED_AGAIN.fetch_add(1, Ordering::Relaxed);
            Err(e2)
        }
    }
}

/// Convenience wrapper for `windows::core::Result<T>` D3D12 allocations.
pub(crate) fn retry_d3d12_oom<T>(
    what: &str,
    bytes: u64,
    attempt: impl FnMut() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    retry_once_with(
        give_back_on(),
        what,
        bytes,
        |e: &windows::core::Error| is_oom_hresult(e.code()),
        reclaim_emergency,
        attempt,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_oom_and_commit_hresults() {
        assert!(is_oom_hresult(HRESULT(HR_E_OUTOFMEMORY)));
        assert!(is_oom_hresult(HRESULT(HR_NOT_ENOUGH_MEMORY)));
        assert!(is_oom_hresult(HRESULT(HR_COMMITMENT_LIMIT)));
        assert!(!is_oom_hresult(HRESULT(0x887A_0005_u32 as i32))); // DXGI_ERROR_DEVICE_REMOVED
        assert!(!is_oom_hresult(HRESULT(0x8007_0057_u32 as i32))); // E_INVALIDARG
    }

    #[test]
    fn retries_strictly_once_on_oom_and_skips_non_oom() {
        let mut calls = 0u32;
        let ok = retry_once_with(
            true,
            "test heap",
            64 << 20,
            |e: &HRESULT| is_oom_hresult(*e),
            || 32 << 20,
            || {
                calls += 1;
                if calls == 1 { Err(HRESULT(HR_E_OUTOFMEMORY)) } else { Ok(42) }
            },
        );
        assert_eq!(ok, Ok(42));
        assert_eq!(calls, 2);

        let mut non_oom_calls = 0u32;
        let err = retry_once_with(
            true,
            "test invalid",
            64 << 20,
            |e: &HRESULT| is_oom_hresult(*e),
            || panic!("must not reclaim on non-OOM"),
            || {
                non_oom_calls += 1;
                Err::<u32, HRESULT>(HRESULT(0x8007_0057_u32 as i32))
            },
        );
        assert!(err.is_err());
        assert_eq!(non_oom_calls, 1);

        let mut disabled_calls = 0u32;
        let err = retry_once_with(
            false,
            "disabled",
            64 << 20,
            |e: &HRESULT| is_oom_hresult(*e),
            || panic!("must not reclaim when disabled"),
            || {
                disabled_calls += 1;
                Err::<u32, HRESULT>(HRESULT(HR_COMMITMENT_LIMIT))
            },
        );
        assert!(err.is_err());
        assert_eq!(disabled_calls, 1);
    }
}
