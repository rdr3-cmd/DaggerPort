//! Double-precision frustum far corners for the title's cull view (+0x55ca220).
//!
//! The title computes `inverse(Cam * Proj * Viewport)` in f32 with reciprocal
//! estimates, causing depth-1 far corners (`w ~ 1e-4`) to jitter by 200-850
//! world units every frame even when the camera is stationary. Nearby HD props,
//! flowers, and bushes at the cull boundary drop out for single frames.
//!
//! Redirecting the 8 cull-view calls at `+0xa1c6c9..+0xa1c914` to recompute
//! the far corner in f64 eliminates single-frame flower/foliage/prop popping
//! at zero measurable runtime cost. Opt out with `DAGGER_CULL_AREA_F64=0`.

use std::sync::OnceLock;

const CORNER_AT: usize = 0x55c_a220;
const CORNER_BYTES: &[u8] = &[
    0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00, 0xc5, 0x78, 0x29, 0x6c, 0x24, 0x70, 0xc5, 0x78, 0x29,
    0x64, 0x24, 0x60, 0xc5, 0x78, 0x29, 0x5c, 0x24, 0x50, 0xc5, 0x78, 0x29, 0x54, 0x24, 0x40, 0xc5,
    0x78, 0x29, 0x4c, 0x24, 0x30, 0xc5, 0x78, 0x29, 0x44, 0x24, 0x20, 0xc5, 0xf8, 0x29, 0x7c, 0x24,
    0x10, 0xc5, 0xf8, 0x29, 0x34, 0x24, 0xc5, 0xf8, 0x28, 0xa9, 0x90, 0x00, 0x00, 0x00, 0xc4, 0xe2,
    0x79, 0x18, 0x41, 0x44, 0xc5, 0x78, 0x28, 0x81, 0xb0, 0x00, 0x00, 0x00, 0xc4, 0x62, 0x79, 0x18,
    0x49, 0x4c, 0xc5, 0xf8, 0x28, 0xb1, 0x80, 0x00, 0x00, 0x00, 0xc4, 0xe2, 0x79, 0x18, 0x59, 0x40,
    0xc5, 0xf8, 0x28, 0xb9, 0xa0, 0x00, 0x00, 0x00,
];

const CALLS: [(usize, [u8; 5]); 8] = [
    (0xa1_c6c9, [0xe8, 0x52, 0xdb, 0xba, 0x04]),
    (0xa1_c6e6, [0xe8, 0x35, 0xdb, 0xba, 0x04]),
    (0xa1_c703, [0xe8, 0x18, 0xdb, 0xba, 0x04]),
    (0xa1_c720, [0xe8, 0xfb, 0xda, 0xba, 0x04]),
    (0xa1_c8ab, [0xe8, 0x70, 0xd9, 0xba, 0x04]),
    (0xa1_c8cd, [0xe8, 0x4e, 0xd9, 0xba, 0x04]),
    (0xa1_c8ef, [0xe8, 0x2c, 0xd9, 0xba, 0x04]),
    (0xa1_c914, [0xe8, 0x07, 0xd9, 0xba, 0x04]),
];

const CAMERA: usize = 0x40;
const PROJECTION: usize = 0x80;
const VIEWPORT: usize = 0x200;

type Corner = unsafe extern "win64" fn(*const u8, f32, f32, *mut [f32; 4], *mut [f32; 4]);
static BASE: OnceLock<usize> = OnceLock::new();

type Matrix = [[f64; 4]; 4];

fn widened(m: &[f32; 16]) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| f64::from(m[r * 4 + c])))
}

fn product(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

fn inverse(m: &Matrix) -> Option<Matrix> {
    let mut a = *m;
    let mut inv: Matrix =
        std::array::from_fn(|r| std::array::from_fn(|c| if r == c { 1.0 } else { 0.0 }));
    for col in 0..4 {
        let pivot = (col..4).max_by(|&x, &y| a[x][col].abs().total_cmp(&a[y][col].abs()))?;
        a.swap(pivot, col);
        inv.swap(pivot, col);
        let d = a[col][col];
        if d == 0.0 || !d.is_finite() {
            return None;
        }
        for c in 0..4 {
            a[col][c] /= d;
            inv[col][c] /= d;
        }
        for r in (0..4).filter(|&r| r != col) {
            let k = a[r][col];
            for c in 0..4 {
                a[r][c] -= k * a[col][c];
                inv[r][c] -= k * inv[col][c];
            }
        }
    }
    Some(inv)
}

fn far_point(
    camera: &[f32; 16],
    projection: &[f32; 16],
    viewport: &[f32; 16],
    x: f32,
    y: f32,
) -> Option<[f32; 4]> {
    let to_viewport = product(&product(&widened(camera), &widened(projection)), &widened(viewport));
    let from_viewport = inverse(&to_viewport)?;
    let at = [f64::from(x), f64::from(y), 1.0, 1.0];
    let h: [f64; 4] = std::array::from_fn(|c| (0..4).map(|k| at[k] * from_viewport[k][c]).sum());
    if h[3] == 0.0 || !h.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some([(h[0] / h[3]) as f32, (h[1] / h[3]) as f32, (h[2] / h[3]) as f32, 1.0])
}

unsafe extern "win64" fn corner(
    slot: *const u8,
    x: f32,
    y: f32,
    near: *mut [f32; 4],
    far: *mut [f32; 4],
) {
    let Some(&base) = BASE.get() else {
        return;
    };
    // SAFETY: verified title function with identical win64 ABI.
    let title = unsafe { std::mem::transmute::<usize, Corner>(base + CORNER_AT) };
    // SAFETY: forwarded arguments from title's cull view builder.
    unsafe { title(slot, x, y, near, far) };
    // SAFETY: slot contains the live camera, projection, and viewport matrices just read by `title`.
    let matrix = |at: usize| unsafe { std::ptr::read_unaligned(slot.add(at).cast::<[f32; 16]>()) };
    if let Some(point) = far_point(&matrix(CAMERA), &matrix(PROJECTION), &matrix(VIEWPORT), x, y) {
        // SAFETY: `far` is the output buffer `title` just wrote.
        unsafe { std::ptr::write_unaligned(far, point) };
    }
}

fn matches_bytes(base: usize, size: usize, at: usize, expected: &[u8]) -> bool {
    if at.checked_add(expected.len()).is_none_or(|end| end > size) {
        return false;
    }
    // SAFETY: bounds checked above against the mapped image size.
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) == expected }
}

/// Installs f64 frustum far-corner recomputation on the retail build unless
/// `DAGGER_CULL_AREA_F64=0|off`. Call before the title runs.
pub fn install(base: usize, size: usize) {
    if matches!(
        std::env::var("DAGGER_CULL_AREA_F64").ok().as_deref().map(str::trim),
        Some("0" | "off" | "OFF" | "false" | "FALSE" | "no" | "NO")
    ) {
        tracing::info!("cull area: left to title f32 (DAGGER_CULL_AREA_F64=0)");
        return;
    }
    if !matches_bytes(base, size, CORNER_AT, CORNER_BYTES)
        || CALLS.iter().any(|&(at, ref call)| !matches_bytes(base, size, at, call))
    {
        tracing::warn!("cull area: skipped, title bytes do not match expected build");
        return;
    }
    let _ = BASE.set(base);
    for (at, call) in CALLS {
        // SAFETY: verified 5-byte direct call sites before title threads start.
        if let Err(error) =
            unsafe { dagger_loader::call_site(base + at, &call, corner as *const () as usize) }
        {
            tracing::warn!(%error, at = %format_args!("+{at:#x}"), "cull area: call site patch failed");
            return;
        }
    }
    tracing::info!("cull area: far frustum corners recomputed in f64 (DAGGER_CULL_AREA_F64=0 disables)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn far_corners_match_exact_far_plane() {
        let c = [-3805.496_f32, -6096.4756, 2592.5566];
        let camera = [
            0.0, 1.0, 0.0, 0.0,
            -1.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            c[1], -c[0], -c[2], 1.0,
        ];
        let projection = [
            1.218_750_1, 0.0, 0.0, 0.0,
            0.0, 2.166_667, 0.0, 0.0,
            0.0, 0.0, -1.000_005, -1.0,
            0.0, 0.0, -0.050_000_25, 0.0,
        ];
        let viewport = [
            208.0, 0.0, 0.0, 0.0,
            0.0, -120.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            208.0, 120.0, 0.0, 1.0,
        ];
        let p = |i: usize| f64::from(projection[i]);
        let z = p(14) / (p(11) - p(10));
        for (x, y, ndc_x, ndc_y) in [
            (0.0, 0.0, -1.0, 1.0),
            (416.0, 0.0, 1.0, 1.0),
            (416.0, 240.0, 1.0, -1.0),
            (0.0, 240.0, -1.0, -1.0),
        ] {
            let seen = [ndc_x * -z / p(0), ndc_y * -z / p(5), z];
            let want = [f64::from(c[0]) + seen[1], f64::from(c[1]) - seen[0], f64::from(c[2]) + seen[2]];
            let got = far_point(&camera, &projection, &viewport, x, y).expect("invertible");
            for k in 0..3 {
                assert!((f64::from(got[k]) - want[k]).abs() < 0.01);
            }
            assert_eq!(got[3], 1.0);
        }
    }
}
