//! Null-bounds guard for the interior pool AABB scan (`title+0x50E7321`).
//!
//! When a newly claimed interior slot has not populated its bounds object yet,
//! the title computes `null + 0x70` and crashes reading aligned floats from `0x70`.
//! Returning a valid 16-byte-aligned inverted empty box lets the scan skip it safely.
//! `DAGGER_INTERIOR_BOUNDS_GUARD=0` disables this guard.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::title_code::{self, Site};

const SCAN: Site = Site {
    at: 0x50E_7321,
    bytes: &[
        0x4A, 0x8B, 0x8C, 0x2B, 0x88, 0x01, 0x00, 0x00, 0xE8, 0xE2, 0x02, 0x00, 0x00, 0xC5, 0xF8, 0x28, 0x08, 0xC5, 0xF8, 0x28,
        0x50, 0x10, 0xC5, 0xF0, 0xC2, 0xC2, 0x02, 0xC5, 0xF8, 0x50, 0xC0, 0xF6, 0xD0, 0xA8, 0x07, 0x0F, 0x85, 0x9C, 0x00, 0x00,
        0x00,
    ],
};
const CALL: usize = 8;
const CALL_BYTES: [u8; 5] = [0xE8, 0xE2, 0x02, 0x00, 0x00];
const BOUNDS_OF: Site = Site { at: 0x50E_7610, bytes: &[0x48, 0x8D, 0x41, BOUNDS as u8, 0xC3] };
const BOUNDS: usize = 0x70;

#[allow(dead_code)]
#[repr(C, align(16))]
struct Box3 {
    least: [f32; 4],
    greatest: [f32; 4],
}

static EMPTY: Box3 = Box3 { least: [1.0, 1.0, 1.0, 0.0], greatest: [-1.0, -1.0, -1.0, 0.0] };
static PASSED: AtomicU64 = AtomicU64::new(0);

extern "system" fn bounds(object: usize) -> usize {
    if object != 0 {
        return object.wrapping_add(BOUNDS);
    }
    let passed = PASSED.fetch_add(1, Relaxed) + 1;
    if title_code::to_say(passed) {
        tracing::info!("interior bounds: skipped {passed} uninitialized interior slots safely");
    }
    &raw const EMPTY as usize
}

/// # Safety
/// `base` is a mapped retail 1.0.2.1 image, called once before title execution starts.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: caller contract.
    unsafe { title_code::compare(base, &[&SCAN, &BOUNDS_OF]) }?;
    // SAFETY: direct call site verified above; signature identical.
    unsafe { dagger_loader::call_site(base + SCAN.at + CALL, &CALL_BYTES, bounds as *const () as usize) }
        .map_err(|e| e.to_string())
}

pub fn install(blake3_hex: &str, base: usize) {
    title_code::guard(
        blake3_hex,
        "DAGGER_INTERIOR_BOUNDS_GUARD",
        "interior bounds",
        "an uninitialized interior bounds slot can crash the game",
        // SAFETY: mapped image before title threads start.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_site_target_and_empty_box_alignment_are_valid() {
        assert_eq!(SCAN.bytes[CALL..CALL + 5], CALL_BYTES);
        let distance = u32::from_le_bytes(CALL_BYTES[1..].try_into().unwrap()) as usize;
        assert_eq!(SCAN.at + CALL + 5 + distance, BOUNDS_OF.at);
        assert_eq!(bounds(0x1234_5000), 0x1234_5070);
        let at = bounds(0);
        assert_eq!(at % 16, 0);
        // SAFETY: points to static `EMPTY`.
        let empty = unsafe { &*(at as *const Box3) };
        assert!((0..3).all(|axis| empty.least[axis] > empty.greatest[axis]));
    }
}
