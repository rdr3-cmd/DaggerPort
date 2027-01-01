//! Shared helpers for byte-verified retail 1.0.2.1 crash guards
//! (`event_pool.rs`, `interior_bounds.rs`, `entity_components.rs`).

/// Retail 1.0.2.1 image BLAKE3 hash these guards are byte-verified against.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// An instruction site in the mapped image: RVA and expected exact bytes.
pub struct Site {
    pub at: usize,
    pub bytes: &'static [u8],
}

fn wanted(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

/// Installs a guard via `place` when the switch is enabled and the image matches `BUILD`.
pub fn guard(blake3_hex: &str, switch: &str, what: &str, without: &str, place: impl FnOnce() -> Result<(), String>) {
    if !wanted(std::env::var(switch).ok().as_deref()) {
        tracing::info!("hook: {what} guard off ({switch})");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(BUILD) {
        tracing::debug!("hook: none for this build ({what})");
        return;
    }
    match place() {
        Ok(()) => tracing::info!("hook: {what} guard on ({switch}=0 turns it off)"),
        Err(why) => tracing::warn!("hook: {what} guard not placed whole: {why}; {without}"),
    }
}

/// Verifies every site matches exact expected bytes before writing any patch.
///
/// # Safety
/// `base` is a mapped image extending past every site in `sites`.
pub unsafe fn compare(base: usize, sites: &[&Site]) -> Result<(), String> {
    for site in sites {
        // SAFETY: caller guarantees `base + site.at..+len` lies inside the mapped image.
        if unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) } != site.bytes {
            return Err(format!("title+{:#x} is not the code this guard was written for", site.at));
        }
    }
    Ok(())
}

/// Power-of-two log throttling helper (1, 2, 4, 8, ...).
pub fn to_say(count: u64) -> bool {
    count.is_power_of_two()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_off_disables_guard() {
        for on in [None, Some(""), Some("1"), Some("on")] {
            assert!(wanted(on), "{on:?}");
        }
        for off in ["0", "off", " OFF ", "false", "no"] {
            assert!(!wanted(Some(off)), "{off}");
        }
    }

    #[test]
    fn non_matching_build_is_skipped() {
        let mut placed = 0;
        let upper = BUILD.to_ascii_uppercase();
        for (hash, expected) in [("", 0), (&BUILD[1..], 0), (BUILD, 1), (upper.as_str(), 2)] {
            guard(hash, "DAGGER_TEST_NO_SUCH_GUARD", "test", "nothing", || {
                placed += 1;
                Ok(())
            });
            assert_eq!(placed, expected, "{hash}");
        }
    }
}
