//! Hair shadowed in the sun with the title's own `rt_local_shadows` (Low).
//! On by default; `DAGGER_HAIR_TILE_SHADOWS=off` (or `0`) leaves the title as it is.
//! The title's bytes are compared first: another build of the title is left alone.
//!
//! What the title does (retail 1.0.2.1, image offsets):
//! The sun's tiled shadows send a tile to the four hair programs
//! (`CS_ShadowRenderTiledMiscHair*`) only when the tile classifier gives it bit
//! 0x8000 for pixels inside a box of type 4. The strand-hair submit (+0x3b0180)
//! adds that box around a character's hair (+0x3b14b9) only when bit 28 of the
//! hair's draw flags is set — which +0x3b10a5 sets only when `rt_local_shadows`
//! is above Low. At Low (Series X retail default), no hair box is created, so
//! hair lit from behind or beside glows unshadowed through its entire volume.
//!
//! Setting bit 28 unconditionally routes hair tiles into the four hair shadow
//! programs (already translated with `Rule::LanePairs` in `dagger-shader`)
//! without altering local light shadows.

/// `cmp byte [rip+...], 0 ; je ; mov cl, [..c29] ; or cl, [..c28] ; mov eax, [rbp-10h] ;
/// movzx ecx, cl ; and ecx, 1 ; shl ecx, 1Ch ; jmp +5`
const BIT28_AT: usize = 0x3b_10a5;
const BIT28: [u8; 35] = [
    0x80, 0x3d, 0x34, 0x9a, 0x9c, 0x08, 0x00, 0x74, 0x1a, 0x8a, 0x0d, 0x75, 0x8b, 0x9a, 0x08, 0x0a,
    0x0d, 0x6e, 0x8b, 0x9a, 0x08, 0x8b, 0x45, 0xf0, 0x0f, 0xb6, 0xc9, 0x83, 0xe1, 0x01, 0xc1, 0xe1,
    0x1c, 0xeb, 0x05,
];
/// `mov eax, [rbp-10h] ; mov ecx, 10000000h ; jmp +3b10cd ; nop5`
const SET_BIT28: [u8; 15] = [
    0x8b, 0x45, 0xf0, 0xb9, 0x00, 0x00, 0x00, 0x10, 0xeb, 0x1e, 0x0f, 0x1f, 0x44, 0x00, 0x00,
];

fn matches(base: usize, size: usize, at: usize, bytes: &[u8]) -> bool {
    if at.checked_add(bytes.len()).is_none_or(|end| end > size) {
        return false;
    }
    // SAFETY: inside the mapped image (checked against its size).
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes }
}

/// Applies the hair tiled sun-shadow patch to the title image of `size` bytes at `base`,
/// unless `DAGGER_HAIR_TILE_SHADOWS=off|0`. Call before the title runs.
pub fn install(base: usize, size: usize) {
    let mode = std::env::var("DAGGER_HAIR_TILE_SHADOWS").unwrap_or_default();
    match mode.trim().to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" => tracing::info!(
            "title patch: hair tile shadows left as the title has them (DAGGER_HAIR_TILE_SHADOWS=off)"
        ),
        "" | "on" | "1" | "true" | "yes" => tracing::info!("title patch: {}", hair_tile_shadows(base, size)),
        other => {
            tracing::warn!(
                "title patch: DAGGER_HAIR_TILE_SHADOWS={other} is not known (on, off); keeping on"
            );
            tracing::info!("title patch: {}", hair_tile_shadows(base, size));
        }
    }
}

fn hair_tile_shadows(base: usize, size: usize) -> String {
    if !matches(base, size, BIT28_AT, &BIT28) {
        return "hair tile shadows left out: title bytes do not match expected build".into();
    }
    // SAFETY: verified whole-instruction block at +0x3b10a5 before title threads start.
    if let Err(e) =
        unsafe { dagger_loader::patch(base + BIT28_AT, &BIT28[..SET_BIT28.len()], &SET_BIT28) }
    {
        return format!("hair tile shadows: title+{BIT28_AT:#x} not patched: {e}");
    }
    "hair tiled sun shadows enabled (bit 28 forced on strand hair; DAGGER_HAIR_TILE_SHADOWS=0 disables)".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_lands_at_block_end() {
        let after_jmp = BIT28_AT + 10;
        assert_eq!(SET_BIT28[8], 0xeb);
        assert_eq!(after_jmp + SET_BIT28[9] as usize, 0x3b_10cd);
        assert_eq!(BIT28[33], 0xeb);
        assert_eq!(BIT28_AT + BIT28.len() + BIT28[34] as usize, 0x3b_10cd);
    }

    #[test]
    fn replaced_bytes_are_whole_instructions() {
        assert_eq!(&BIT28[..2], &[0x80, 0x3d]);
        assert_eq!(BIT28[7], 0x74);
        assert_eq!(&BIT28[9..11], &[0x8a, 0x0d]);
        assert_eq!(SET_BIT28.len(), 7 + 2 + 6);
        assert_eq!(SET_BIT28[3], 0xb9);
        assert_eq!(u32::from_le_bytes(SET_BIT28[4..8].try_into().unwrap()), 1 << 28);
    }

    #[test]
    fn mismatched_image_is_untouched() {
        let image = vec![0xccu8; 0x40_0000];
        let base = image.as_ptr() as usize;
        assert!(hair_tile_shadows(base, image.len()).contains("left out"));
        assert!(hair_tile_shadows(base, 0x3b_10c0).contains("left out"));
    }
}
