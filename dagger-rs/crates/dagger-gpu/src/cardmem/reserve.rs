//! DXGI local video memory reservation floor (`DAGGER_CARD_RESERVE`).
//!
//! On 3–12 GB GPUs (such as 6 GB / 8 GB cards), Windows WDDM can evict part of
//! the game's VRAM into system RAM over PCIe whenever background apps or DWM
//! allocate memory, causing severe frame-time spikes. Calling
//! `IDXGIAdapter3::SetVideoMemoryReservation` once before swap-chain creation
//! asks Windows to protect the offered floor (`AvailableForReservation`, ~3.7 GB
//! on an 8 GB card) without raising or distorting the DXGI budget.

use std::ffi::OsStr;

/// Automatic reservation range: 3 GiB (above typical iGPUs) through 12.5 GiB.
const LEAST_CARD: u64 = 3 << 30;
const MOST_CARD: u64 = 25 << 29;

/// Parsed `DAGGER_CARD_RESERVE` configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ask {
    /// Default: reserve all offered bytes on 3–12 GB dedicated GPUs.
    Auto,
    Off,
    /// Reserve all offered bytes on any GPU.
    On,
    /// Reserve up to this many bytes on any GPU.
    Bytes(u64),
}

pub(crate) fn parse(value: Option<&OsStr>) -> Ask {
    let Some(value) = value else { return Ask::Auto };
    let word = value.to_string_lossy().trim().to_ascii_lowercase();
    match word.as_str() {
        "" => Ask::Auto,
        "0" | "off" | "false" | "no" => Ask::Off,
        "1" | "on" | "true" | "yes" => Ask::On,
        _ => match word.parse::<u64>().ok().and_then(|mb| mb.checked_mul(1 << 20)) {
            Some(bytes) => Ask::Bytes(bytes),
            None => {
                tracing::warn!(
                    value = %word,
                    "card memory: DAGGER_CARD_RESERVE is neither on, off nor whole MB; using auto"
                );
                Ask::Auto
            }
        },
    }
}

/// Computes the exact reservation bytes for a GPU of `dedicated` VRAM where
/// DXGI offers `offered` bytes and manual `--card-budget` is `limit` (0 = auto).
pub(crate) fn amount(ask: Ask, dedicated: u64, offered: u64, limit: u64) -> u64 {
    let wanted = match ask {
        Ask::Off => 0,
        Ask::Auto if !(LEAST_CARD..=MOST_CARD).contains(&dedicated) => 0,
        Ask::Auto | Ask::On => offered,
        Ask::Bytes(bytes) => bytes.min(offered),
    };
    if limit == 0 { wanted } else { wanted.min(limit) }
}

/// Submits the reservation request and logs the outcome.
pub(crate) fn ask_for<E: std::fmt::Display>(bytes: u64, set: impl FnOnce(u64) -> Result<(), E>) -> u64 {
    if bytes == 0 {
        return 0;
    }
    match set(bytes) {
        Ok(()) => {
            tracing::info!(
                "card memory: reserved {} MB local VRAM floor with Windows (DAGGER_CARD_RESERVE)",
                bytes >> 20
            );
            bytes
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "card memory: Windows declined {} MB VRAM reservation; continuing without reservation",
                bytes >> 20
            );
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    #[test]
    fn parses_keywords_and_megabytes() {
        assert_eq!(parse(None), Ask::Auto);
        for off in ["0", "off", "FALSE", " no "] {
            assert_eq!(parse(Some(OsStr::new(off))), Ask::Off);
        }
        for on in ["1", "on", "True", "yes"] {
            assert_eq!(parse(Some(OsStr::new(on))), Ask::On);
        }
        assert_eq!(parse(Some(OsStr::new("3000"))), Ask::Bytes(3000 * MB));
        assert_eq!(parse(Some(OsStr::new("invalid"))), Ask::Auto);
    }

    #[test]
    fn auto_reserves_for_mid_range_cards_and_respects_caps() {
        assert_eq!(amount(Ask::Auto, 7957 * MB, 3718 * MB, 0), 3718 * MB);
        assert_eq!(amount(Ask::Auto, 5996 * MB, 2800 * MB, 0), 2800 * MB);
        assert_eq!(amount(Ask::Auto, 12282 * MB, 5865 * MB, 0), 5865 * MB);
        assert_eq!(amount(Ask::Auto, 2 * GB, 1 * GB, 0), 0);
        assert_eq!(amount(Ask::Auto, 16 * GB, 7 * GB, 0), 0);
        assert_eq!(amount(Ask::On, 16 * GB, 7 * GB, 0), 7 * GB);
        assert_eq!(amount(Ask::Off, 8 * GB, 3718 * MB, 0), 0);
        assert_eq!(amount(Ask::Bytes(6 * GB), 8 * GB, 3718 * MB, 0), 3718 * MB);
        assert_eq!(amount(Ask::Auto, 8 * GB, 4 * GB, 3 * GB), 3 * GB);
    }

    #[test]
    fn refusal_returns_zero_cleanly() {
        assert_eq!(ask_for(0, |_| -> Result<(), &str> { panic!("must not call for 0") }), 0);
        assert_eq!(ask_for(GB, |b| if b == GB { Ok(()) } else { Err("bad") }), GB);
        assert_eq!(ask_for(GB, |_| Err("denied")), 0);
    }
}
