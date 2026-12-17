//! The overlay's font: our own glyphs for the printable ASCII characters,
//! five pixels wide and nine high (seven above the baseline, two below
//! it), drawn here by hand. `#` is a pixel set; rows top to bottom, split
//! by `/`. [`glyph`] smooths them to ten by eighteen (Scale2x), which
//! rounds the diagonals.

/// Glyphs from 0x20 (space) to 0x7E (tilde).
const GLYPHS: [&str; 95] = [
    "...../...../...../...../...../...../...../...../.....", // space
    "..#../..#../..#../..#../..#../...../..#../...../.....", // !
    ".#.#./.#.#./...../...../...../...../...../...../.....", // "
    ".#.#./.#.#./#####/.#.#./#####/.#.#./.#.#./...../.....", // #
    "..#../.####/#.#../.###./..#.#/####./..#../...../.....", // $
    "##.../##..#/...#./..#../.#.../#..##/...##/...../.....", // %
    ".##../#..#./#.#../.#.../#.#.#/#..#./.##.#/...../.....", // &
    "..#../..#../...../...../...../...../...../...../.....", // '
    "...#./..#../.#.../.#.../.#.../..#../...#./...../.....", // (
    ".#.../..#../...#./...#./...#./..#../.#.../...../.....", // )
    "...../..#../#.#.#/.###./#.#.#/..#../...../...../.....", // *
    "...../..#../..#../#####/..#../..#../...../...../.....", // +
    "...../...../...../...../...../..#../..#../.#.../.....", // ,
    "...../...../...../#####/...../...../...../...../.....", // -
    "...../...../...../...../...../...../..#../...../.....", // .
    "...../....#/...#./..#../.#.../#..../...../...../.....", // /
    ".###./#...#/#..##/#.#.#/##..#/#...#/.###./...../.....", // 0
    "..#../.##../..#../..#../..#../..#../.###./...../.....", // 1
    ".###./#...#/....#/...#./..#../.#.../#####/...../.....", // 2
    "#####/...#./..#../...#./....#/#...#/.###./...../.....", // 3
    "...#./..##./.#.#./#..#./#####/...#./...#./...../.....", // 4
    "#####/#..../####./....#/....#/#...#/.###./...../.....", // 5
    "..##./.#.../#..../####./#...#/#...#/.###./...../.....", // 6
    "#####/....#/...#./..#../.#.../.#.../.#.../...../.....", // 7
    ".###./#...#/#...#/.###./#...#/#...#/.###./...../.....", // 8
    ".###./#...#/#...#/.####/....#/...#./.##../...../.....", // 9
    "...../...../..#../...../...../..#../...../...../.....", // :
    "...../...../..#../...../...../..#../.#.../...../.....", // ;
    "...#./..#../.#.../#..../.#.../..#../...#./...../.....", // <
    "...../...../#####/...../#####/...../...../...../.....", // =
    ".#.../..#../...#./....#/...#./..#../.#.../...../.....", // >
    ".###./#...#/....#/...#./..#../...../..#../...../.....", // ?
    ".###./#...#/....#/.##.#/#.#.#/#.#.#/.###./...../.....", // @
    ".###./#...#/#...#/#####/#...#/#...#/#...#/...../.....", // A
    "####./#...#/#...#/####./#...#/#...#/####./...../.....", // B
    ".###./#...#/#..../#..../#..../#...#/.###./...../.....", // C
    "###../#..#./#...#/#...#/#...#/#..#./###../...../.....", // D
    "#####/#..../#..../####./#..../#..../#####/...../.....", // E
    "#####/#..../#..../####./#..../#..../#..../...../.....", // F
    ".###./#...#/#..../#.###/#...#/#...#/.####/...../.....", // G
    "#...#/#...#/#...#/#####/#...#/#...#/#...#/...../.....", // H
    ".###./..#../..#../..#../..#../..#../.###./...../.....", // I
    "..###/...#./...#./...#./...#./#..#./.##../...../.....", // J
    "#...#/#..#./#.#../##.../#.#../#..#./#...#/...../.....", // K
    "#..../#..../#..../#..../#..../#..../#####/...../.....", // L
    "#...#/##.##/#.#.#/#.#.#/#...#/#...#/#...#/...../.....", // M
    "#...#/#...#/##..#/#.#.#/#..##/#...#/#...#/...../.....", // N
    ".###./#...#/#...#/#...#/#...#/#...#/.###./...../.....", // O
    "####./#...#/#...#/####./#..../#..../#..../...../.....", // P
    ".###./#...#/#...#/#...#/#.#.#/#..#./.##.#/...../.....", // Q
    "####./#...#/#...#/####./#.#../#..#./#...#/...../.....", // R
    ".####/#..../#..../.###./....#/....#/####./...../.....", // S
    "#####/..#../..#../..#../..#../..#../..#../...../.....", // T
    "#...#/#...#/#...#/#...#/#...#/#...#/.###./...../.....", // U
    "#...#/#...#/#...#/#...#/#...#/.#.#./..#../...../.....", // V
    "#...#/#...#/#...#/#.#.#/#.#.#/#.#.#/.#.#./...../.....", // W
    "#...#/#...#/.#.#./..#../.#.#./#...#/#...#/...../.....", // X
    "#...#/#...#/#...#/.#.#./..#../..#../..#../...../.....", // Y
    "#####/....#/...#./..#../.#.../#..../#####/...../.....", // Z
    ".###./.#.../.#.../.#.../.#.../.#.../.###./...../.....", // [
    "...../#..../.#.../..#../...#./....#/...../...../.....", // backslash
    ".###./...#./...#./...#./...#./...#./.###./...../.....", // ]
    "..#../.#.#./#...#/...../...../...../...../...../.....", // ^
    "...../...../...../...../...../...../#####/...../.....", // _
    ".#.../..#../...../...../...../...../...../...../.....", // `
    "...../...../.###./....#/.####/#...#/.####/...../.....", // a
    "#..../#..../#.##./##..#/#...#/#...#/####./...../.....", // b
    "...../...../.###./#..../#..../#...#/.###./...../.....", // c
    "....#/....#/.##.#/#..##/#...#/#...#/.####/...../.....", // d
    "...../...../.###./#...#/#####/#..../.###./...../.....", // e
    "..##./.#..#/.#.../###../.#.../.#.../.#.../...../.....", // f
    "...../...../.####/#...#/#...#/#...#/.####/....#/.###.", // g
    "#..../#..../#.##./##..#/#...#/#...#/#...#/...../.....", // h
    "..#../...../.##../..#../..#../..#../.###./...../.....", // i
    "...#./...../..##./...#./...#./...#./...#./#..#./.##..", // j
    "#..../#..../#..#./#.#../##.../#.#../#..#./...../.....", // k
    ".##../..#../..#../..#../..#../..#../.###./...../.....", // l
    "...../...../##.#./#.#.#/#.#.#/#.#.#/#.#.#/...../.....", // m
    "...../...../#.##./##..#/#...#/#...#/#...#/...../.....", // n
    "...../...../.###./#...#/#...#/#...#/.###./...../.....", // o
    "...../...../####./#...#/#...#/#...#/####./#..../#....", // p
    "...../...../.####/#...#/#...#/#...#/.####/....#/....#", // q
    "...../...../#.##./##..#/#..../#..../#..../...../.....", // r
    "...../...../.###./#..../.###./....#/####./...../.....", // s
    ".#.../.#.../###../.#.../.#.../.#..#/..##./...../.....", // t
    "...../...../#...#/#...#/#...#/#..##/.##.#/...../.....", // u
    "...../...../#...#/#...#/#...#/.#.#./..#../...../.....", // v
    "...../...../#...#/#...#/#.#.#/#.#.#/.#.#./...../.....", // w
    "...../...../#...#/.#.#./..#../.#.#./#...#/...../.....", // x
    "...../...../#...#/#...#/#...#/#...#/.####/....#/.###.", // y
    "...../...../#####/...#./..#../.#.../#####/...../.....", // z
    "...#./..#../..#../.#.../..#../..#../...#./...../.....", // {
    "..#../..#../..#../..#../..#../..#../..#../...../.....", // |
    ".#.../..#../..#../...#./..#../..#../.#.../...../.....", // }
    "...../...../.#.../#.#.#/...#./...../...../...../.....", // ~
];

/// A glyph's size before smoothing.
pub(crate) const WIDTH: usize = 5;
pub(crate) const HEIGHT: usize = 9;

/// The glyph of `c` as rows of bits (bit 4 the left column), a box for
/// what the font does not have.
fn rows(c: char) -> [u8; HEIGHT] {
    let code = c as u32;
    if !(0x20..0x7F).contains(&code) {
        return [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F, 0, 0];
    }
    let mut out = [0u8; HEIGHT];
    for (row, text) in GLYPHS[(code - 0x20) as usize]
        .split('/')
        .enumerate()
        .take(HEIGHT)
    {
        out[row] = text
            .bytes()
            .fold(0, |bits, b| (bits << 1) | u8::from(b == b'#'));
    }
    out
}

/// The glyph of `c` smoothed to twice its size: `2 * HEIGHT` rows of
/// `2 * WIDTH` pixels, true where set.
pub(crate) fn glyph(c: char) -> [[bool; 2 * WIDTH]; 2 * HEIGHT] {
    let rows = rows(c);
    let at = |x: isize, y: isize| {
        (0..WIDTH as isize).contains(&x)
            && (0..HEIGHT as isize).contains(&y)
            && rows[y as usize] >> (WIDTH as isize - 1 - x) & 1 != 0
    };
    let mut out = [[false; 2 * WIDTH]; 2 * HEIGHT];
    for y in 0..HEIGHT as isize {
        for x in 0..WIDTH as isize {
            // Scale2x: each pixel becomes four, a corner taking the colour
            // of the two neighbours beside it when those agree and the two
            // across disagree.
            let p = at(x, y);
            let (up, left, right, down) = (at(x, y - 1), at(x - 1, y), at(x + 1, y), at(x, y + 1));
            let e0 = if left == up && left != down && up != right {
                up
            } else {
                p
            };
            let e1 = if up == right && up != left && right != down {
                right
            } else {
                p
            };
            let e2 = if down == left && down != right && left != up {
                left
            } else {
                p
            };
            let e3 = if right == down && right != up && down != left {
                down
            } else {
                p
            };
            let (ox, oy) = (2 * x as usize, 2 * y as usize);
            out[oy][ox] = e0;
            out[oy][ox + 1] = e1;
            out[oy + 1][ox] = e2;
            out[oy + 1][ox + 1] = e3;
        }
    }
    out
}

/// An anti-aliased TrueType glyph bitmap (65-level coverage `0..=64`).
pub(crate) struct RasterGlyph {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) origin_x: i32,
    pub(crate) origin_y: i32,
    pub(crate) cell_inc_x: i32,
    pub(crate) alpha: Vec<u8>,
}

/// Cached printable ASCII (`0x20..=0x7E`) TrueType glyphs at one pixel size and weight.
pub(crate) struct FontFace {
    glyphs: [Option<RasterGlyph>; 95],
}

impl FontFace {
    pub(crate) fn get(&self, c: char) -> Option<&RasterGlyph> {
        let code = c as u32;
        if !(0x20..0x7F).contains(&code) {
            return None;
        }
        self.glyphs[(code - 0x20) as usize].as_ref()
    }
}

/// Returns a cached anti-aliased TrueType monospace face (`Consolas`) rasterized
/// via Windows GDI at `em_px` pixels, or `None` if unavailable (caller falls back
/// to [`glyph`]).
pub(crate) fn truetype_face(em_px: u32, bold: bool) -> Option<std::sync::Arc<FontFace>> {
    #[cfg(windows)]
    {
        win32_tt::face(em_px, bold)
    }
    #[cfg(not(windows))]
    {
        let _ = (em_px, bold);
        None
    }
}

#[cfg(windows)]
mod win32_tt {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex, OnceLock};

    use super::{FontFace, RasterGlyph};

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    #[allow(dead_code)]
    struct GlyphMetrics {
        black_box_x: u32,
        black_box_y: u32,
        glyph_origin: Point,
        cell_inc_x: i16,
        cell_inc_y: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Fixed {
        fract: u16,
        value: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Mat2 {
        e_m11: Fixed,
        e_m12: Fixed,
        e_m21: Fixed,
        e_m22: Fixed,
    }

    #[link(name = "gdi32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn SelectObject(hdc: *mut c_void, obj: *mut c_void) -> *mut c_void;
        fn DeleteObject(obj: *mut c_void) -> i32;
        fn CreateFontW(
            c_height: i32,
            c_width: i32,
            c_escapement: i32,
            c_orientation: i32,
            c_weight: i32,
            b_italic: u32,
            b_underline: u32,
            b_strike_out: u32,
            i_char_set: u32,
            i_out_precision: u32,
            i_clip_precision: u32,
            i_quality: u32,
            i_pitch_and_family: u32,
            psz_face_name: *const u16,
        ) -> *mut c_void;
        fn GetGlyphOutlineW(
            hdc: *mut c_void,
            u_char: u32,
            fu_format: u32,
            lpgm: *mut GlyphMetrics,
            cj_buffer: u32,
            pv_buffer: *mut c_void,
            lpmat2: *const Mat2,
        ) -> u32;
    }

    const GGO_GRAY8_BITMAP: u32 = 6;
    const GDI_ERROR: u32 = 0xFFFF_FFFF;
    const DEFAULT_CHARSET: u32 = 1;
    const OUT_TT_PRECIS: u32 = 4;
    const CLIP_DEFAULT_PRECIS: u32 = 0;
    const ANTIALIASED_QUALITY: u32 = 4;
    const FIXED_MODERN: u32 = 1 | (3 << 4);
    const FW_NORMAL: i32 = 400;
    const FW_BOLD: i32 = 700;

    /// UTF-16LE NUL-terminated `"Consolas"`.
    const FACE_CONSOLAS: [u16; 9] = [
        b'C' as u16,
        b'o' as u16,
        b'n' as u16,
        b's' as u16,
        b'o' as u16,
        b'l' as u16,
        b'a' as u16,
        b's' as u16,
        0,
    ];

    const IDENTITY: Mat2 = Mat2 {
        e_m11: Fixed { fract: 0, value: 1 },
        e_m12: Fixed { fract: 0, value: 0 },
        e_m21: Fixed { fract: 0, value: 0 },
        e_m22: Fixed { fract: 0, value: 1 },
    };

    pub(super) fn face(em_px: u32, bold: bool) -> Option<Arc<FontFace>> {
        static CACHE: OnceLock<Mutex<HashMap<(u32, bool), Option<Arc<FontFace>>>>> = OnceLock::new();
        let key = (em_px.clamp(8, 96), bold);
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(cached) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return cached.clone();
        }
        let built = build_face(key.0, key.1).map(Arc::new);
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, built.clone());
        built
    }

    fn build_face(em_px: u32, bold: bool) -> Option<FontFace> {
        // SAFETY: self-contained GDI memory DC created, used, and destroyed on this thread.
        let hdc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        if hdc.is_null() {
            return None;
        }
        let weight = if bold { FW_BOLD } else { FW_NORMAL };
        // SAFETY: valid NUL-terminated UTF-16 face name.
        let hfont = unsafe {
            CreateFontW(
                -(em_px as i32),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                FIXED_MODERN,
                FACE_CONSOLAS.as_ptr(),
            )
        };
        if hfont.is_null() {
            // SAFETY: hdc is non-null.
            unsafe { DeleteDC(hdc) };
            return None;
        }
        // SAFETY: both hdc and hfont are valid handles owned by this function.
        let prev = unsafe { SelectObject(hdc, hfont) };
        let mut glyphs: [Option<RasterGlyph>; 95] = std::array::from_fn(|_| None);
        let mut scratch: Vec<u8> = Vec::new();
        let mut any_ok = false;

        for code in 0x21u32..0x7Fu32 {
            let mut gm = GlyphMetrics::default();
            // SAFETY: querying required buffer size for one glyph into valid `gm`.
            let bytes = unsafe {
                GetGlyphOutlineW(
                    hdc,
                    code,
                    GGO_GRAY8_BITMAP,
                    &mut gm,
                    0,
                    std::ptr::null_mut(),
                    &IDENTITY,
                )
            };
            if bytes == GDI_ERROR || bytes == 0 {
                continue;
            }
            let need = bytes as usize;
            if scratch.len() < need {
                scratch.resize(need, 0);
            }
            // SAFETY: `scratch` holds at least `bytes` writable bytes.
            let got = unsafe {
                GetGlyphOutlineW(
                    hdc,
                    code,
                    GGO_GRAY8_BITMAP,
                    &mut gm,
                    bytes,
                    scratch.as_mut_ptr().cast(),
                    &IDENTITY,
                )
            };
            if got == GDI_ERROR || gm.black_box_x == 0 || gm.black_box_y == 0 {
                continue;
            }
            let w = gm.black_box_x as usize;
            let h = gm.black_box_y as usize;
            let stride = (w + 3) & !3;
            if stride.saturating_mul(h) > scratch.len() {
                continue;
            }
            let mut alpha = Vec::with_capacity(w * h);
            for row in 0..h {
                alpha.extend_from_slice(&scratch[row * stride..row * stride + w]);
            }
            glyphs[(code - 0x20) as usize] = Some(RasterGlyph {
                width: gm.black_box_x,
                height: gm.black_box_y,
                origin_x: gm.glyph_origin.x,
                origin_y: gm.glyph_origin.y,
                cell_inc_x: i32::from(gm.cell_inc_x),
                alpha,
            });
            any_ok = true;
        }

        // SAFETY: restoring previous GDI object and releasing temporary font & DC.
        unsafe {
            SelectObject(hdc, prev);
            DeleteObject(hfont);
            DeleteDC(hdc);
        }
        any_ok.then_some(FontFace { glyphs })
    }
}
