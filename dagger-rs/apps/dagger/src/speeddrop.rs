//! Prevents camera/movement speed from demoting rising texture mip bands
//! (`DAGGER_NO_SPEED_DROP`, on by default; set `0` or `off` to disable).
//!
//! The title's streaming tick lowers rising mip bands by one step whenever
//! camera speed exceeds `g_tex_stream_speed_threshold_q` (`motion + 0x30`).
//! Holding that f32 threshold at `1.0e6` keeps character, NPC, sign, and road
//! textures upgrading to full resolution while walking, turning, or driving.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

const HELD: f32 = 1.0e6;
const THRESHOLD: usize = 0x30;
const POLL: Duration = Duration::from_millis(5);

fn enabled(asked: Option<&str>) -> bool {
    !matches!(
        asked.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Starts holding the title's speed-drop threshold at `1e6` for this build.
///
/// # Safety
/// `base` is the mapped base address of the image identified by `blake3_hex`.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !enabled(std::env::var("DAGGER_NO_SPEED_DROP").ok().as_deref()) {
        tracing::info!("speed drop: left to title default (DAGGER_NO_SPEED_DROP=0)");
        return;
    }
    let Some(m) = dagger_game::hooks::hooks(blake3_hex).and_then(|h| h.mip_counts) else {
        return;
    };
    let at = base + m.motion + THRESHOLD;
    static REWRITES: AtomicU64 = AtomicU64::new(0);
    let started = std::thread::Builder::new().name("dagger-speeddrop".into()).spawn(move || loop {
        // SAFETY: aligned f32 global inside the title's static mapped image.
        let now = unsafe { (at as *const f32).read_volatile() };
        if now.to_bits() != HELD.to_bits() {
            REWRITES.fetch_add(1, Relaxed);
            // SAFETY: threshold f32 read by the title's texture streamer.
            unsafe { (at as *mut f32).write_volatile(HELD) };
        }
        std::thread::sleep(POLL);
    });
    match started {
        Ok(_) => tracing::info!(
            at = format_args!("{at:#x}"),
            "speed drop: holding texture stream speed threshold at 1e6 (DAGGER_NO_SPEED_DROP=0 disables)"
        ),
        Err(error) => tracing::warn!(%error, "speed drop: could not start hold thread"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_by_default_and_opt_out_works() {
        assert!(enabled(None));
        assert!(enabled(Some("1")));
        assert!(enabled(Some("on")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some(" off ")));
        assert!(!enabled(Some("false")));
    }
}
