//! Panels of text the layer draws over the frame it presents: the settings
//! menu (`dagger_hle::settings`) in the middle, the performance panel
//! ([`perf`]) in the top left corner, and the pipelines' progress
//! (`crate::pipeline`) in the middle of the top, each shown and hidden on
//! its own.
//! Drawn on the host side, at the output size, after the title's frame is
//! copied into the swap chain's buffer.
//!
//! A panel is opaque. It is drawn into pixels on the processor once per
//! change of its content, into an upload buffer of its own, and each
//! present while it shows copies that buffer into the back buffer
//! (`CopyTextureRegion`), on either path a picture reaches the swap chain
//! by (`Host::present`, and frame generation's own presents). With none
//! shown, the present reads one flag and nothing else is done; nothing runs
//! on the recording threads. The performance panel is rasterized and
//! uploaded by its own worker, so a present only records the copy.

mod font;
mod glass;
pub mod perf;

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The colour of a span of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Heading,
    Text,
    Dim,
    /// A value as it stands.
    Value,
    /// A value fixed elsewhere (by the environment).
    Fixed,
    /// "Takes effect at once".
    Now,
    /// "Takes effect at the next start".
    Later,
    /// A colour of its own (the performance panel's memory pools).
    Rgb([u8; 3]),
}

/// What a row is, which sets its height and its background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    Plain,
    /// The panel's title row.
    Title,
    /// A segmented glass navigation tab bar (`items` evenly spaced, `active` highlighted).
    Tabs { items: Vec<String>, active: usize },
    /// The row the cursor is on.
    Selected,
    /// A thin row with a line across.
    Rule,
    /// A bar graph across the row, oldest bar first, the newest against
    /// the right margin: each bar's height (255 the row's) and colour.
    /// Its spans are not drawn.
    Bars(Vec<(u8, Tone)>),
    /// A row of two lines' height whose first span is drawn at twice the
    /// size (each of its characters takes two columns); the other spans
    /// stand on its baseline.
    Head,
    /// A thin bar across the row, `thick` pixels high before scaling, a
    /// pixel below the row's top: a dim track, the parts laid on it from
    /// the left (each's length in 65,535ths of the track, and its colour),
    /// and a light mark across the row's height at `mark` (the same
    /// scale). The row is three pixels higher than the bar. Its spans are
    /// not drawn.
    Meter { parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8 },
}

/// Text at a column of the panel's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub column: u16,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub band: Band,
    pub spans: Vec<Span>,
}

/// A panel: rows of spans on a grid `columns` characters wide (what is
/// past the edge is cut).
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub columns: u16,
    pub rows: Vec<Row>,
}

/// A place a panel is drawn at, each with a panel of its own: the middle
/// of the output (the menu's, [`show`]), its top left corner
/// ([`show_in_corner`]) and the middle of its top ([`show_at_top`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Middle = 0,
    Corner = 1,
    Top = 2,
}

const PLACES: [Place; 3] = [Place::Middle, Place::Corner, Place::Top];

/// A place's panel: whether it shows, and the panel with its number (one
/// more at each show, over all places).
struct Slot {
    shown: AtomicBool,
    panel: Mutex<Option<(u64, Panel)>>,
}

static SLOTS: [Slot; 3] = [const { Slot { shown: AtomicBool::new(false), panel: Mutex::new(None) } }; 3];
/// Whether any panel shows: the one thing the present reads while none does.
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Held while a place's flag and [`SHOWN`] change together, so that one
/// place hiding does not clear [`SHOWN`] while the other is being shown.
static CHANGING: Mutex<()> = Mutex::new(());
static NUMBER: AtomicU64 = AtomicU64::new(0);

fn put(place: Place, panel: Panel) {
    let slot = &SLOTS[place as usize];
    let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
    *slot.panel.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, panel));
    mark_shown(place);
}

fn mark_shown(place: Place) {
    let slot = &SLOTS[place as usize];
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    slot.shown.store(true, Ordering::Release);
    SHOWN.store(true, Ordering::Release);
}

fn take_away(place: Place) {
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    SLOTS[place as usize].shown.store(false, Ordering::Release);
    SHOWN.store(SLOTS.iter().any(|s| s.shown.load(Ordering::Acquire)), Ordering::Release);
}

/// Shows `panel` in the middle from the next present on, in place of the
/// one shown there.
pub fn show(panel: Panel) {
    put(Place::Middle, panel);
}

/// Shows no panel in the middle from the next present on.
pub fn hide() {
    take_away(Place::Middle);
}

/// Shows `panel` in the top left corner from the next present on, in place
/// of the one shown there.
pub(crate) fn show_in_corner(panel: Panel) {
    put(Place::Corner, panel);
}

/// Shows no panel in the corner from the next present on.
pub(crate) fn hide_corner() {
    take_away(Place::Corner);
}

/// Shows `panel` in the middle of the top from the next present on, in
/// place of the one shown there.
pub(crate) fn show_at_top(panel: Panel) {
    put(Place::Top, panel);
}

/// Shows no panel at the top from the next present on.
pub(crate) fn hide_top() {
    take_away(Place::Top);
}

/// Whether a panel is to be drawn.
pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Acquire)
}

/// A cell of the grid before scaling: the smoothed glyph (10 x 18) and a
/// pixel of space on either side and below it.
const CELL_W: u32 = 12;
const GLYPH_H: u32 = 18;
/// Rows' heights before scaling, and the panel's margin.
const ROW_H: u32 = 26;
const TITLE_H: u32 = 34;
const TABS_H: u32 = 38;
const RULE_H: u32 = 12;
const MARGIN: u32 = 20;
const GLASS_PAD: u32 = 24;
const GLASS_RADIUS: u32 = 18;

/// How a panel is drawn: the scale of its pixels, and its spacing before
/// scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    /// Pixels of the picture for one before scaling; need not be whole.
    scale: f32,
    /// Around the rows, and between the panel's sides and its text.
    margin: u32,
    /// A plain row's height.
    row: u32,
    /// A line around the panel.
    border: bool,
}

impl Look {
    /// The settings menu's, at a whole scale.
    fn menu(scale: u32) -> Look {
        Look { scale: scale as f32, margin: MARGIN, row: ROW_H, border: true }
    }

    /// The frosted-glass F10 Control Center look: generous modern spacing, no hard outer box border.
    fn glass(scale: f32) -> Look {
        Look { scale, margin: 26, row: 28, border: false }
    }

    /// The corner and top banner panels: closer set, with a crisp launcher card border.
    fn corner(scale: f32) -> Look {
        Look { scale, margin: 12, row: 22, border: true }
    }

    /// A length before scaling, in the picture's pixels.
    fn px(&self, v: u32) -> u32 {
        (v as f32 * self.scale).round() as u32
    }
}

/// Theme palette for all in-game overlays (F9 performance HUD, F10 settings
/// menu, and pipeline compilation banner). Mirrors the DAGGER launcher's CSS
/// design tokens (`launcher/src/theme.css`), defaulting to **Ember** (dark
/// volcanic charcoal & orange) and overridable via `DAGGER_OVERLAY_THEME`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverlayPalette {
    bg: [u8; 3],
    bg_elevated: [u8; 3],
    surface: [u8; 3],
    surface_hover: [u8; 3],
    border: [u8; 3],
    border_strong: [u8; 3],
    fg: [u8; 3],
    fg_muted: [u8; 3],
    fg_subtle: [u8; 3],
    accent: [u8; 3],
    ok: [u8; 3],
    warn: [u8; 3],
    danger: [u8; 3],
}

fn blend(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round().clamp(0.0, 255.0) as u8)
}

fn parse_hex_rgb(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

impl OverlayPalette {
    /// DaggerPort's signature look: deep carbon-slate glass with Crimson-Rose -> Electric-Cyan accents.
    const DAGGER: Self = Self {
        bg: [0x08, 0x0b, 0x12],
        bg_elevated: [0x0e, 0x13, 0x20],
        surface: [0x13, 0x1a, 0x2a],
        surface_hover: [0x1c, 0x25, 0x3b],
        border: [0x22, 0x2c, 0x42],
        border_strong: [0x35, 0x45, 0x66],
        fg: [0xf1, 0xf5, 0xfb],
        fg_muted: [0x8b, 0x99, 0xb5],
        fg_subtle: [0x58, 0x65, 0x80],
        accent: [0xff, 0x2e, 0x63],
        ok: [0x00, 0xe5, 0xa8],
        warn: [0xff, 0xb8, 0x30],
        danger: [0xff, 0x3b, 0x5c],
    };

    const EMBER: Self = Self {
        bg: [0x0c, 0x0b, 0x0a],
        bg_elevated: [0x14, 0x12, 0x10],
        surface: [0x1c, 0x19, 0x17],
        surface_hover: [0x26, 0x22, 0x1f],
        border: [0x2a, 0x25, 0x22],
        border_strong: [0x43, 0x3b, 0x35],
        fg: [0xf5, 0xf2, 0xee],
        fg_muted: [0xa8, 0x9f, 0x96],
        fg_subtle: [0x73, 0x6a, 0x62],
        accent: [0xf9, 0x73, 0x16],
        ok: [0x4a, 0xde, 0x80],
        warn: [0xfb, 0xbf, 0x24],
        danger: [0xf8, 0x71, 0x71],
    };

    const OBSIDIAN: Self = Self {
        bg: [0x0c, 0x0c, 0x0c],
        bg_elevated: [0x12, 0x12, 0x12],
        surface: [0x18, 0x18, 0x18],
        surface_hover: [0x22, 0x22, 0x22],
        border: [0x26, 0x26, 0x26],
        border_strong: [0x3e, 0x3e, 0x3e],
        fg: [0xf2, 0xf2, 0xf2],
        fg_muted: [0xa3, 0xa3, 0xa3],
        fg_subtle: [0x6e, 0x6e, 0x6e],
        accent: [0xf5, 0xf5, 0xf5],
        ok: [0x7f, 0xa6, 0x8a],
        warn: [0xbf, 0xa0, 0x6c],
        danger: [0xbf, 0x75, 0x75],
    };

    const PAPER: Self = Self {
        bg: [0xf7, 0xf6, 0xf3],
        bg_elevated: [0xfd, 0xfd, 0xfc],
        surface: [0xef, 0xed, 0xe8],
        surface_hover: [0xe5, 0xe2, 0xdb],
        border: [0xde, 0xdb, 0xd4],
        border_strong: [0xb5, 0xb0, 0xa6],
        fg: [0x14, 0x14, 0x13],
        fg_muted: [0x52, 0x50, 0x4c],
        fg_subtle: [0x82, 0x7f, 0x78],
        accent: [0x14, 0x14, 0x13],
        ok: [0x3f, 0x6b, 0x4b],
        warn: [0x8f, 0x6c, 0x2e],
        danger: [0x94, 0x3d, 0x3d],
    };

    const ZINC: Self = Self {
        bg: [0x18, 0x18, 0x1b],
        bg_elevated: [0x1f, 0x1f, 0x23],
        surface: [0x27, 0x27, 0x2c],
        surface_hover: [0x31, 0x31, 0x38],
        border: [0x32, 0x32, 0x3a],
        border_strong: [0x4d, 0x4d, 0x59],
        fg: [0xf4, 0xf4, 0xf6],
        fg_muted: [0xa1, 0xa1, 0xaa],
        fg_subtle: [0x71, 0x71, 0x7a],
        accent: [0xf4, 0xf4, 0xf6],
        ok: [0x7e, 0xa6, 0x8d],
        warn: [0xc2, 0xa4, 0x6e],
        danger: [0xc2, 0x78, 0x7c],
    };

    const CHALK: Self = Self {
        bg: [0xe6, 0xe6, 0xe4],
        bg_elevated: [0xf0, 0xf0, 0xee],
        surface: [0xdc, 0xdc, 0xd9],
        surface_hover: [0xd0, 0xd0, 0xcc],
        border: [0xc4, 0xc4, 0xc0],
        border_strong: [0x92, 0x92, 0x8d],
        fg: [0x17, 0x17, 0x17],
        fg_muted: [0x4a, 0x4a, 0x48],
        fg_subtle: [0x72, 0x72, 0x6f],
        accent: [0x1a, 0x1a, 0x1a],
        ok: [0x38, 0x61, 0x44],
        warn: [0x87, 0x64, 0x28],
        danger: [0x8c, 0x38, 0x38],
    };

    const INK: Self = Self {
        bg: [0x00, 0x00, 0x00],
        bg_elevated: [0x08, 0x08, 0x08],
        surface: [0x11, 0x11, 0x11],
        surface_hover: [0x1d, 0x1d, 0x1d],
        border: [0x2c, 0x2c, 0x2c],
        border_strong: [0x68, 0x68, 0x68],
        fg: [0xff, 0xff, 0xff],
        fg_muted: [0xc2, 0xc2, 0xc2],
        fg_subtle: [0x80, 0x80, 0x80],
        accent: [0xff, 0xff, 0xff],
        ok: [0xff, 0xff, 0xff],
        warn: [0xb8, 0xb8, 0xb8],
        danger: [0xff, 0xff, 0xff],
    };

    fn from_preset(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "dagger" => Some(Self::DAGGER),
            "ember" => Some(Self::EMBER),
            "obsidian" => Some(Self::OBSIDIAN),
            "paper" => Some(Self::PAPER),
            "zinc" => Some(Self::ZINC),
            "chalk" => Some(Self::CHALK),
            "ink" => Some(Self::INK),
            _ => None,
        }
    }

    fn parse(spec: &str) -> Self {
        let mut p = Self::DAGGER;
        for part in spec.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((key, val)) = part.split_once('=') {
                if key.eq_ignore_ascii_case("preset") {
                    if let Some(preset) = Self::from_preset(val) {
                        p = preset;
                    }
                    continue;
                }
                let Some(rgb) = parse_hex_rgb(val) else { continue };
                match key.trim().to_ascii_lowercase().as_str() {
                    "bg" => p.bg = rgb,
                    "bg-elevated" => p.bg_elevated = rgb,
                    "surface" => p.surface = rgb,
                    "surface-hover" => p.surface_hover = rgb,
                    "border" => p.border = rgb,
                    "border-strong" => p.border_strong = rgb,
                    "fg" => p.fg = rgb,
                    "fg-muted" => p.fg_muted = rgb,
                    "fg-subtle" => p.fg_subtle = rgb,
                    "accent" => p.accent = rgb,
                    "ok" => p.ok = rgb,
                    "warn" => p.warn = rgb,
                    "danger" => p.danger = rgb,
                    _ => {}
                }
            } else if let Some(preset) = Self::from_preset(part) {
                p = preset;
            }
        }
        p
    }

    fn selected_band(&self) -> [u8; 3] {
        blend(self.surface_hover, self.accent, 0.20)
    }

    fn accent_alt(&self) -> [u8; 3] {
        if self.accent == Self::DAGGER.accent {
            [0x08, 0xd9, 0xd6]
        } else {
            blend(self.accent, [0x08, 0xd9, 0xd6], 0.45)
        }
    }

    fn text(&self) -> [u8; 3] {
        blend(self.fg, self.fg_muted, 0.12)
    }
}

fn palette() -> &'static OverlayPalette {
    static PALETTE: OnceLock<OverlayPalette> = OnceLock::new();
    PALETTE.get_or_init(|| {
        std::env::var("DAGGER_OVERLAY_THEME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| OverlayPalette::parse(&s))
            .unwrap_or(OverlayPalette::DAGGER)
    })
}

pub(crate) fn accent_rgb() -> [u8; 3] {
    palette().accent
}

pub(crate) fn ok_rgb() -> [u8; 3] {
    palette().ok
}

pub(crate) fn warn_rgb() -> [u8; 3] {
    palette().warn
}

pub(crate) fn danger_rgb() -> [u8; 3] {
    palette().danger
}

pub(crate) fn free_rgb() -> [u8; 3] {
    palette().border_strong
}

pub(crate) fn other_rgb() -> [u8; 3] {
    palette().fg_subtle
}

pub(crate) fn unnamed_rgb() -> [u8; 3] {
    palette().surface_hover
}

fn tone(t: Tone) -> [u8; 3] {
    let p = palette();
    match t {
        Tone::Heading => p.fg,
        Tone::Text => p.text(),
        Tone::Dim => p.fg_muted,
        Tone::Value => p.accent,
        Tone::Fixed => p.warn,
        Tone::Now => p.ok,
        Tone::Later => p.warn,
        Tone::Rgb(colour) => colour,
    }
}

fn row_height(band: &Band, look: &Look) -> u32 {
    match band {
        Band::Title => if look.border { TITLE_H } else { 42 },
        Band::Tabs { .. } => TABS_H,
        Band::Rule => RULE_H,
        Band::Bars(_) | Band::Head => 2 * look.row,
        Band::Meter { thick, .. } => u32::from(*thick) + 3,
        Band::Plain | Band::Selected => look.row,
    }
}

/// Where the first row starts before scaling: a title row sits directly
/// below the top accent bar, any other a margin below it.
fn top(panel: &Panel, look: &Look) -> u32 {
    if panel.rows.first().is_some_and(|r| r.band == Band::Title) {
        if look.border { 4 } else { 10 }
    } else {
        look.margin
    }
}

/// The panel's size in pixels before scaling.
fn size(panel: &Panel, look: &Look) -> (u32, u32) {
    let width = 2 * look.margin + u32::from(panel.columns) * CELL_W;
    let height = top(panel, look) + look.margin + panel.rows.iter().map(|r| row_height(&r.band, look)).sum::<u32>();
    (width, height)
}

/// The largest whole scale at which the menu's panel fits the output (opaque fallback).
fn scale(panel: &Panel, width: u32, height: u32) -> u32 {
    let (w, h) = size(panel, &Look::menu(1));
    let mut s = (height / 1080).max(1);
    while s > 0 && (w * s > width || h * s > height) {
        s -= 1;
    }
    s
}

/// Fractional scale for the frosted-glass F10 Control Center so it looks crisp and
/// spacious on 1080p, 1440p, 3440x1440 ultrawide, and 4K displays alike.
fn glass_look(panel: &Panel, width: u32, height: u32) -> Option<(Look, u32, u32)> {
    let base = Look::glass(1.0);
    let (w, h) = size(panel, &base);
    let total_w = (w + 2 * GLASS_PAD) as f32;
    let total_h = (h + 2 * GLASS_PAD) as f32;
    let max_fit = ((width as f32 * 0.90) / total_w).min((height as f32 * 0.90) / total_h);
    if max_fit < 0.55 {
        return None;
    }
    let ideal = (height as f32 / 1120.0).clamp(0.75, 2.0).min(max_fit);
    let q = ((ideal * 8.0).floor() / 8.0).clamp(0.5, 2.5);
    let look = Look::glass(q);
    let pad_px = look.px(GLASS_PAD).max(12);
    let radius_px = look.px(GLASS_RADIUS).max(10);
    let full_w = look.px(w) + 2 * pad_px;
    let full_h = look.px(h) + 2 * pad_px;
    (full_w <= width && full_h <= height).then_some((look, pad_px, radius_px))
}

/// Draws the vector DaggerPort blade emblem inside `[bx0..bx0+bw, by0..by0+bh]`.
fn draw_dagger_emblem(
    pixels: &mut [[u8; 3]],
    width: u32,
    height: u32,
    bx0: u32,
    by0: u32,
    bw: u32,
    bh: u32,
    p: &OverlayPalette,
) {
    if bw < 6 || bh < 6 {
        return;
    }
    let alt = p.accent_alt();
    let badge_bg = blend(p.bg_elevated, alt, 0.24);
    let badge_border = blend(p.border_strong, p.accent, 0.45);
    let blade_light = [0xf4, 0xf7, 0xfb];
    let blade_steel = [0x9e, 0xa8, 0xbc];
    let grip_dark = [0x24, 0x29, 0x38];
    let grip_hi = [0x3d, 0x45, 0x5c];

    for ly in 0..bh {
        let py = by0 + ly;
        if py >= height {
            break;
        }
        let v = (ly as f32 + 0.5) / bh as f32 * 2.0 - 1.0;
        let row = (py * width) as usize;
        for lx in 0..bw {
            let px = bx0 + lx;
            if px >= width {
                break;
            }
            // Cut 1px from all 4 badge corners for a crisp rounded-square frame.
            let corner = (lx == 0 || lx + 1 == bw) && (ly == 0 || ly + 1 == bh);
            if corner {
                continue;
            }
            let u = (lx as f32 + 0.5) / bw as f32 * 2.0 - 1.0;
            let on_edge = lx == 0 || lx + 1 == bw || ly == 0 || ly + 1 == bh;
            let mut col = if on_edge {
                badge_border
            } else {
                blend(badge_bg, p.bg, (ly as f32 / bh as f32) * 0.45)
            };

            // Blade (tapers to a sharp point at v = -0.78).
            if (-0.78..0.18).contains(&v) {
                let half_w = if v < -0.22 {
                    ((v + 0.78) / 0.56) * 0.27
                } else {
                    0.27 - ((v + 0.22) / 0.40) * 0.05
                };
                if u.abs() <= half_w {
                    col = if u < 0.0 { blade_light } else { blade_steel };
                }
            }
            // Crossguard (Neon Pink -> Electric Violet gradient bar).
            if (0.18..0.34).contains(&v) && u.abs() <= 0.58 {
                let t = ((u + 0.58) / 1.16).clamp(0.0, 1.0);
                col = blend(p.accent, alt, t);
            }
            // Grip.
            if (0.34..0.64).contains(&v) && u.abs() <= 0.13 {
                col = if u < 0.0 { grip_hi } else { grip_dark };
            }
            // Glowing pommel diamond.
            if u.abs() + (v - 0.75).abs() <= 0.17 {
                col = p.accent;
            }
            pixels[row + px as usize] = col;
        }
    }
}

/// A panel drawn: `width` x `height` pixels, RGB, rows top to bottom.
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 3]>,
}

/// Mutable RGB pixel buffer with crisp rectangle and gradient primitives.
struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<[u8; 3]>,
}

impl Canvas {
    fn new(width: u32, height: u32, bg_top: [u8; 3], bg_bot: [u8; 3]) -> Self {
        let mut pixels = vec![bg_bot; (width * height) as usize];
        for y in 0..height {
            let t = if height > 1 { y as f32 / (height - 1) as f32 } else { 0.0 };
            let col = blend(bg_top, bg_bot, (t * 1.15).clamp(0.0, 1.0));
            let row = (y * width) as usize;
            pixels[row..row + width as usize].fill(col);
        }
        Self { width, height, pixels }
    }

    fn fill(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, colour: [u8; 3]) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        if x0 >= x1 {
            return;
        }
        for y in y0..y1.min(self.height) {
            let row = (y * self.width) as usize;
            self.pixels[row + x0 as usize..row + x1 as usize].fill(colour);
        }
    }

    fn fill_hgrad(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, left_c: [u8; 3], right_c: [u8; 3]) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        let span_w = x1.saturating_sub(x0);
        if span_w == 0 {
            return;
        }
        let denom = span_w.saturating_sub(1).max(1) as f32;
        for y in y0..y1.min(self.height) {
            let row = (y * self.width) as usize;
            for x in x0..x1 {
                let t = (x - x0) as f32 / denom;
                self.pixels[row + x as usize] = blend(left_c, right_c, t);
            }
        }
    }

    fn fill_vgrad(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, top_c: [u8; 3], bot_c: [u8; 3]) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        let y1 = y1.min(self.height);
        let span_h = y1.saturating_sub(y0);
        if x0 >= x1 || span_h == 0 {
            return;
        }
        let denom = span_h.saturating_sub(1).max(1) as f32;
        for y in y0..y1 {
            let t = (y - y0) as f32 / denom;
            let c = blend(top_c, bot_c, t);
            let row = (y * self.width) as usize;
            self.pixels[row + x0 as usize..row + x1 as usize].fill(c);
        }
    }
}

/// Draws `panel` as `look` has it. Uses anti-aliased TrueType `Consolas`
/// glyphs via Windows GDI when available, falling back to Scale2x coverage
/// rasterization otherwise.
fn raster(panel: &Panel, look: Look) -> Picture {
    let p = palette();
    let alt = p.accent_alt();
    let (w, h) = size(panel, &look);
    let px = |v: u32| look.px(v);
    let (width, height) = (px(w).max(1), px(h).max(1));
    let one = px(1).max(1);
    let mut canvas = Canvas::new(width, height, p.bg_elevated, p.bg);

    if look.border {
        canvas.fill(0, 0, width, one, p.border_strong);
        canvas.fill(0, height - one, width, height, p.border_strong);
        canvas.fill(0, 0, one, height, p.border_strong);
        canvas.fill(width - one, 0, width, height, p.border_strong);
    }
    let mut y = top(panel, &look);
    // Text, drawn once the bands are down: column, top before scaling, the
    // glyphs' size (1, or 2 for a head row's first span), bold flag, text, colour.
    let mut texts: Vec<(u32, u32, u32, bool, &str, [u8; 3])> = Vec::new();
    let mut emblem_box: Option<(u32, u32, u32, u32)> = None;

    for row in &panel.rows {
        let rh = row_height(&row.band, &look);
        let (y0, y1) = (px(y), px(y + rh));
        match &row.band {
            Band::Title => {
                let left_bg = blend(p.bg_elevated, p.accent, 0.14);
                let right_bg = blend(p.bg_elevated, alt, 0.10);
                canvas.fill_hgrad(one, y0, width.saturating_sub(one), y1, left_bg, right_bg);
                canvas.fill_hgrad(
                    one,
                    y1.saturating_sub(one),
                    width.saturating_sub(one),
                    y1,
                    p.accent,
                    alt,
                );
                if row.spans.first().is_some_and(|s| s.column >= 3) {
                    let bh = y1.saturating_sub(y0).saturating_sub(px(6).max(4));
                    let bw = bh.min(px(2 * CELL_W).saturating_sub(px(2)));
                    let bx = px(look.margin);
                    let by = y0 + y1.saturating_sub(y0).saturating_sub(bh) / 2;
                    emblem_box = Some((bx, by, bw, bh));
                }
            }
            Band::Tabs { items, active } => {
                let left = px(look.margin);
                let right = width.saturating_sub(left);
                canvas.fill(left, y0 + px(4), right, y1.saturating_sub(px(4)), p.surface);
                if !items.is_empty() {
                    let seg_w = (right.saturating_sub(left)) / items.len() as u32;
                    let ax0 = left + (*active as u32) * seg_w;
                    let ax1 = (ax0 + seg_w).min(right);
                    canvas.fill_hgrad(ax0, y0 + px(4), ax1, y1.saturating_sub(px(4)), p.selected_band(), blend(p.surface, alt, 0.2));
                    let col_step = u32::from(panel.columns) / items.len() as u32;
                    for (idx, item) in items.iter().enumerate() {
                        let col = idx as u32 * col_step + col_step.saturating_sub(item.len() as u32) / 2;
                        let c = if idx == *active { p.fg } else { p.fg_muted };
                        texts.push((col, y + rh.saturating_sub(GLYPH_H) / 2, 1, idx == *active, item.as_str(), c));
                    }
                }
                y += rh;
                continue;
            }
            Band::Selected => {
                let left = px(look.margin.saturating_sub(6));
                let right = width.saturating_sub(px(look.margin / 2));
                let sel_l = p.selected_band();
                let sel_r = blend(p.surface, alt, 0.16);
                canvas.fill_hgrad(left, y0, right, y1, sel_l, sel_r);
                let edge_c = blend(p.border_strong, alt, 0.40);
                canvas.fill(left, y0, right, (y0 + 1).min(y1), edge_c);
                canvas.fill(left, y1.saturating_sub(1), right, y1, blend(p.border, p.accent, 0.25));
                let pill_w = px(4).max(2);
                canvas.fill_vgrad(left, y0, (left + pill_w).min(right), y1, alt, p.accent);
            }
            Band::Rule => {
                let line = px(y + rh / 2);
                let lx = px(look.margin);
                let rx = width.saturating_sub(lx);
                canvas.fill_hgrad(lx, line, rx, (line + one).min(height), blend(p.border_strong, p.accent, 0.28), blend(p.bg, p.border, 0.45));
            }
            Band::Bars(bars) => {
                // Continuous high-density area-filled telemetry waveform with glowing crest.
                let (left, right) = (look.margin, w - look.margin);
                let (bx0, bx1) = (px(left), px(right));
                let base = y + rh - 1;
                let base_px = px(base);
                canvas.fill_vgrad(bx0, y0, bx1, y1, blend(p.bg, p.surface, 0.65), p.surface);
                canvas.fill(bx0, y0, bx1, (y0 + 1).min(y1), p.border);
                canvas.fill(bx0, y1.saturating_sub(1), bx1, y1, p.border_strong);
                canvas.fill(bx0, y0, (bx0 + 1).min(bx1), y1, p.border);
                canvas.fill(bx1.saturating_sub(1), y0, bx1, y1, p.border);
                let grid_c = blend(p.surface, p.border_strong, 0.55);
                let chart_h = base_px.saturating_sub(y0);
                if chart_h >= 9 {
                    let g1 = y0 + chart_h / 3;
                    let g2 = y0 + (chart_h * 2) / 3;
                    canvas.fill(bx0 + 1, g1, bx1.saturating_sub(1), (g1 + 1).min(base_px), grid_c);
                    canvas.fill(bx0 + 1, g2, bx1.saturating_sub(1), (g2 + 1).min(base_px), grid_c);
                }
                let shown = bars.len().min(((right - left) / 2) as usize);
                let mut x = right - shown as u32 * 2;
                for &(tall, tone_of) in &bars[bars.len() - shown..] {
                    let bar = (u32::from(tall) * (rh - 2) / 255).max(u32::from(tall > 0));
                    let bar_c = tone(tone_of);
                    let top_px = px(base - bar);
                    let x0_px = px(x);
                    let x1_px = px(x + 2).max(x0_px + 1);
                    canvas.fill_vgrad(
                        x0_px,
                        top_px,
                        x1_px,
                        base_px,
                        blend(bar_c, p.surface, 0.20),
                        blend(p.surface, bar_c, 0.14),
                    );
                    if base_px.saturating_sub(top_px) >= 2 {
                        let crest = (top_px + px(2).max(1)).min(base_px);
                        canvas.fill(x0_px, top_px, x1_px, crest, blend(bar_c, [0xff, 0xff, 0xff], 0.30));
                    }
                    x += 2;
                }
                y += rh;
                continue;
            }
            Band::Meter { parts, mark, thick } => {
                let (left, right) = (px(look.margin), px(w - look.margin));
                let (top, bottom) = (px(y + 1), px(y + 1 + u32::from(*thick)));
                let bottom = bottom.max(top + 2);
                canvas.fill(left, top, right, bottom, p.surface);
                let along = |at: u64| left + (at * u64::from(right - left) / u64::from(u16::MAX)) as u32;
                let mut at = 0u64;
                for &(len, colour) in parts {
                    let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                    let sx0 = along(at);
                    let sx1 = along(next);
                    if sx1 > sx0 {
                        canvas.fill_vgrad(sx0, top, sx1, bottom, colour, blend(colour, p.bg, 0.25));
                        if bottom.saturating_sub(top) >= 3 {
                            canvas.fill(sx0, top, sx1, top + 1, blend(colour, [0xff, 0xff, 0xff], 0.28));
                        }
                    }
                    at = next;
                }
                if let Some(mark) = mark {
                    let x = along(u64::from(*mark)).min(right.saturating_sub(one));
                    if x > left {
                        canvas.fill(x - 1, y0, x, y1, blend(p.surface, p.fg, 0.35));
                    }
                    canvas.fill(x, y0, x + one, y1, p.fg);
                }
                y += rh;
                continue;
            }
            Band::Plain | Band::Head => {}
        }
        // Glyphs sit in the middle of their row. In a head row the first
        // span's are twice the size and the others stand on its baseline (a
        // glyph's is 14 of its 18 rows down).
        let head = row.band == Band::Head;
        let title_row = row.band == Band::Title;
        let selected_row = row.band == Band::Selected;
        let first = y + rh.saturating_sub(GLYPH_H * if head { 2 } else { 1 }) / 2;
        for (n, span) in row.spans.iter().enumerate() {
            let (big, at) = match (head, n) {
                (true, 0) => (2, first),
                (true, _) => (1, first + 14),
                (false, _) => (1, first),
            };
            let bold = title_row
                || (head && n == 0)
                || selected_row
                || span.tone == Tone::Heading;
            texts.push((u32::from(span.column), at, big, bold, span.text.as_str(), tone(span.tone)));
        }
        y += rh;
    }

    if let Some((bx, by, bw, bh)) = emblem_box {
        draw_dagger_emblem(&mut canvas.pixels, width, height, bx, by, bw, bh, p);
    }

    if look.border {
        // Distinct DaggerPort chrome: full-height left neon rail (Crimson-Rose -> Electric-Cyan)
        // plus a crisp hairline right/top/bottom frame (no retro 4-corner brackets).
        let rail = px(5).max(3).min(width / 4);
        canvas.fill_vgrad(0, 0, rail, height, p.accent, alt);
        // Subtle soft bleed beside the vertical rail.
        let glow_x = (rail + px(1).max(1)).min(width);
        canvas.fill_vgrad(rail, one, glow_x, height.saturating_sub(one), blend(p.bg_elevated, p.accent, 0.25), blend(p.bg, alt, 0.25));
    }

    let pixels = &mut canvas.pixels;

    for (column, top, big, bold, text, colour) in texts {
        let cell_h = px(GLYPH_H * big).max(1);
        let cell_w = px(CELL_W * big).max(1);
        let em_px = ((cell_h as f32) * 0.92).round() as u32;
        let tt_face = font::truetype_face(em_px, bold);
        let cell_baseline = (cell_h as i32 * 14) / 18;

        for (i, c) in text.chars().enumerate() {
            let column = column + i as u32 * big;
            if column + big > u32::from(panel.columns) {
                break;
            }
            if c == ' ' {
                continue;
            }
            let cell_x0 = px(look.margin + column * CELL_W);
            let cell_y0 = px(top);

            if let Some(rg) = tt_face.as_deref().and_then(|f| f.get(c)) {
                let pad_x = (cell_w as i32 - rg.cell_inc_x) / 2;
                let dx0 = cell_x0 as i32 + pad_x + rg.origin_x;
                let dy0 = cell_y0 as i32 + cell_baseline - rg.origin_y;
                let gw = rg.width as usize;
                for gy in 0..rg.height as usize {
                    let py = dy0 + gy as i32;
                    if py < 0 || py as u32 >= height {
                        continue;
                    }
                    let row = (py as u32 * width) as usize;
                    let src_row = gy * gw;
                    for gx in 0..gw {
                        let cov = rg.alpha[src_row + gx];
                        if cov == 0 {
                            continue;
                        }
                        let px_x = dx0 + gx as i32;
                        if px_x < 0 || px_x as u32 >= width {
                            continue;
                        }
                        let alpha = (f32::from(cov.min(64)) / 64.0).powf(0.85);
                        let at = row + px_x as usize;
                        pixels[at] = blend(pixels[at], colour, alpha);
                    }
                }
                continue;
            }

            // Fallback: built-in Scale2x pixel glyph.
            let glyph = font::glyph(c);
            let left = look.margin + column * CELL_W + big;
            let k = look.scale * big as f32;
            let (x0, y0) = (px(left), cell_y0);
            let x1 = px(left + glyph[0].len() as u32 * big).min(width);
            let y1 = px(top + GLYPH_H * big).min(height);
            for y in y0..y1 {
                let (v0, v1) = ((y - y0) as f32 / k, (y + 1 - y0) as f32 / k);
                for x in x0..x1 {
                    let (u0, u1) = ((x - x0) as f32 / k, (x + 1 - x0) as f32 / k);
                    let mut cover = 0.0f32;
                    for gy in (v0 as usize)..glyph.len().min(v1.ceil() as usize) {
                        let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                        for gx in (u0 as usize)..glyph[gy].len().min(u1.ceil() as usize) {
                            if glyph[gy][gx] {
                                cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                            }
                        }
                    }
                    let cover = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        let at = (y * width + x) as usize;
                        pixels[at] = blend(pixels[at], colour, cover);
                    }
                }
            }
        }
    }
    Picture {
        width,
        height,
        pixels: canvas.pixels,
    }
}

/// An alpha-composited RGBA UI layer drawn over the live frosted-glass GPU backdrop.
pub(crate) struct PictureRgba {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 4]>,
}

/// Anti-aliased SDF rounded-rectangle & translucent glass vector UI canvas.
struct RgbaCanvas {
    width: u32,
    height: u32,
    pixels: Vec<[u8; 4]>,
}

fn sdf_round_box(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = ((x1 - x0) * 0.5).max(0.5);
    let hy = ((y1 - y0) * 0.5).max(0.5);
    let rad = r.min(hx).min(hy).max(0.0);
    let qx = (px - cx).abs() - hx + rad;
    let qy = (py - cy).abs() - hy + rad;
    let out = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    out + inside - rad
}

impl RgbaCanvas {
    fn new(width: u32, height: u32) -> Self {
        Self { width, height, pixels: vec![[0, 0, 0, 0]; (width * height) as usize] }
    }

    #[inline]
    fn blend_pixel(&mut self, x: u32, y: u32, rgb: [u8; 3], alpha: f32) {
        if x >= self.width || y >= self.height || alpha <= 0.001 {
            return;
        }
        let fa = alpha.clamp(0.0, 1.0);
        let at = (y * self.width + x) as usize;
        let dst = self.pixels[at];
        let da = f32::from(dst[3]) / 255.0;
        let out_a = fa + da * (1.0 - fa);
        if out_a <= 1e-5 {
            return;
        }
        let inv = 1.0 / out_a;
        let da_rem = da * (1.0 - fa);
        let r = ((f32::from(rgb[0]) * fa + f32::from(dst[0]) * da_rem) * inv).round().clamp(0.0, 255.0) as u8;
        let g = ((f32::from(rgb[1]) * fa + f32::from(dst[1]) * da_rem) * inv).round().clamp(0.0, 255.0) as u8;
        let b = ((f32::from(rgb[2]) * fa + f32::from(dst[2]) * da_rem) * inv).round().clamp(0.0, 255.0) as u8;
        let a = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        self.pixels[at] = [r, g, b, a];
    }

    fn fill_round_hgrad(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        left_c: [u8; 3],
        right_c: [u8; 3],
        alpha: f32,
    ) {
        let ix0 = (x0.floor() as i32 - 1).max(0) as u32;
        let iy0 = (y0.floor() as i32 - 1).max(0) as u32;
        let ix1 = (x1.ceil() as u32 + 2).min(self.width);
        let iy1 = (y1.ceil() as u32 + 2).min(self.height);
        let span = (x1 - x0).max(1.0);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let d = sdf_round_box(px, py, x0, y0, x1, y1, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    let t = ((px - x0) / span).clamp(0.0, 1.0);
                    self.blend_pixel(x, y, blend(left_c, right_c, t), cov * alpha);
                }
            }
        }
    }

    fn fill_round_vgrad(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        top_c: [u8; 3],
        bot_c: [u8; 3],
        alpha_top: f32,
        alpha_bot: f32,
    ) {
        let ix0 = (x0.floor() as i32 - 1).max(0) as u32;
        let iy0 = (y0.floor() as i32 - 1).max(0) as u32;
        let ix1 = (x1.ceil() as u32 + 2).min(self.width);
        let iy1 = (y1.ceil() as u32 + 2).min(self.height);
        let span = (y1 - y0).max(1.0);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let t = ((py - y0) / span).clamp(0.0, 1.0);
            let col = blend(top_c, bot_c, t);
            let a = alpha_top + (alpha_bot - alpha_top) * t;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let d = sdf_round_box(px, py, x0, y0, x1, y1, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(x, y, col, cov * a);
                }
            }
        }
    }

    fn stroke_round_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        thickness: f32,
        top_c: [u8; 3],
        bot_c: [u8; 3],
        alpha_top: f32,
        alpha_bot: f32,
    ) {
        let ix0 = (x0.floor() as i32 - 2).max(0) as u32;
        let iy0 = (y0.floor() as i32 - 2).max(0) as u32;
        let ix1 = (x1.ceil() as u32 + 3).min(self.width);
        let iy1 = (y1.ceil() as u32 + 3).min(self.height);
        let span_y = (y1 - y0).max(1.0);
        let half_t = (thickness * 0.5).max(0.5);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let ty = ((py - y0) / span_y).clamp(0.0, 1.0);
            let col = blend(top_c, bot_c, ty);
            let a = alpha_top + (alpha_bot - alpha_top) * ty;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let d = sdf_round_box(px, py, x0, y0, x1, y1, r);
                let dist = (d + half_t).abs() - half_t;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(x, y, col, cov * a);
                }
            }
        }
    }

    /// Feathered horizontal luminous glass hairline divider.
    fn fill_feathered_rule(&mut self, x0: u32, x1: u32, y: u32, h: u32, left_c: [u8; 3], right_c: [u8; 3], peak_a: f32) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        let span = x1.saturating_sub(x0);
        if span < 4 {
            return;
        }
        let denom = (span - 1) as f32;
        for py in y..(y + h.max(1)).min(self.height) {
            for px in x0..x1 {
                let t = (px - x0) as f32 / denom;
                let feather = (t * 6.0).min(1.0).min(((1.0 - t) * 6.0).min(1.0));
                let col = blend(left_c, right_c, t);
                self.blend_pixel(px, py, col, peak_a * feather);
            }
        }
    }

    fn draw_text_at(
        &mut self,
        x0_px: u32,
        y0_px: u32,
        cell_w: u32,
        cell_h: u32,
        max_x: u32,
        bold: bool,
        text: &str,
        colour: [u8; 3],
        shadow: bool,
        scale: f32,
    ) {
        let em_px = ((cell_h as f32) * 0.90).round() as u32;
        let tt_face = font::truetype_face(em_px, bold);
        let cell_baseline = (cell_h as i32 * 14) / 18;
        let shadow_off = (scale.round() as i32).max(1);

        for (i, c) in text.chars().enumerate() {
            let cx0 = x0_px + i as u32 * cell_w;
            if cx0 + cell_w > max_x {
                break;
            }
            if c == ' ' {
                continue;
            }
            if let Some(rg) = tt_face.as_deref().and_then(|f| f.get(c)) {
                let pad_x = (cell_w as i32 - rg.cell_inc_x) / 2;
                let dx0 = cx0 as i32 + pad_x + rg.origin_x;
                let dy0 = y0_px as i32 + cell_baseline - rg.origin_y;
                let gw = rg.width as usize;
                if shadow {
                    for gy in 0..rg.height as usize {
                        let py = dy0 + gy as i32 + shadow_off;
                        if py < 0 || py as u32 >= self.height {
                            continue;
                        }
                        let src_row = gy * gw;
                        for gx in 0..gw {
                            let cov = rg.alpha[src_row + gx];
                            if cov == 0 {
                                continue;
                            }
                            let px_x = dx0 + gx as i32;
                            if px_x < 0 || px_x as u32 >= self.width {
                                continue;
                            }
                            let alpha = (f32::from(cov.min(64)) / 64.0).powf(0.85) * 0.42;
                            self.blend_pixel(px_x as u32, py as u32, [0x03, 0x05, 0x0a], alpha);
                        }
                    }
                }
                for gy in 0..rg.height as usize {
                    let py = dy0 + gy as i32;
                    if py < 0 || py as u32 >= self.height {
                        continue;
                    }
                    let src_row = gy * gw;
                    for gx in 0..gw {
                        let cov = rg.alpha[src_row + gx];
                        if cov == 0 {
                            continue;
                        }
                        let px_x = dx0 + gx as i32;
                        if px_x < 0 || px_x as u32 >= self.width {
                            continue;
                        }
                        let alpha = (f32::from(cov.min(64)) / 64.0).powf(0.84);
                        self.blend_pixel(px_x as u32, py as u32, colour, alpha);
                    }
                }
                continue;
            }
            // Fallback pixel glyph.
            let glyph = font::glyph(c);
            let k = scale.max(0.5);
            let gx0 = cx0 + (scale.round() as u32);
            let gx1 = (gx0 + ((glyph[0].len() as f32) * k).round() as u32).min(self.width);
            let gy1 = (y0_px + cell_h).min(self.height);
            for y in y0_px..gy1 {
                let (v0, v1) = ((y - y0_px) as f32 / k, (y + 1 - y0_px) as f32 / k);
                for x in gx0..gx1 {
                    let (u0, u1) = ((x - gx0) as f32 / k, (x + 1 - gx0) as f32 / k);
                    let mut cover = 0.0f32;
                    for gy in (v0 as usize)..glyph.len().min(v1.ceil() as usize) {
                        let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                        for gx in (u0 as usize)..glyph[gy].len().min(u1.ceil() as usize) {
                            if glyph[gy][gx] {
                                cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                            }
                        }
                    }
                    let cover = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        self.blend_pixel(x, y, colour, cover);
                    }
                }
            }
        }
    }
}

/// Draws the frosted-glass DaggerPort blade emblem with rounded glass capsule & luminous rim.
fn draw_dagger_emblem_rgba(
    canvas: &mut RgbaCanvas,
    bx0: u32,
    by0: u32,
    bw: u32,
    bh: u32,
    p: &OverlayPalette,
) {
    if bw < 8 || bh < 8 {
        return;
    }
    let alt = p.accent_alt();
    let rad = (bw.min(bh) as f32) * 0.28;
    let (fx0, fy0, fx1, fy1) = (bx0 as f32, by0 as f32, (bx0 + bw) as f32, (by0 + bh) as f32);
    canvas.fill_round_hgrad(fx0, fy0, fx1, fy1, rad, blend(p.surface, alt, 0.35), blend(p.surface, p.accent, 0.32), 0.72);
    canvas.stroke_round_rect(fx0, fy0, fx1, fy1, rad, 1.2, [0xe6, 0xf6, 0xff], alt, 0.55, 0.28);

    let blade_light = [0xf7, 0xfa, 0xff];
    let blade_steel = [0xa8, 0xb6, 0xcf];
    let grip_dark = [0x26, 0x2d, 0x3e];
    let grip_hi = [0x47, 0x52, 0x6d];

    for ly in 0..bh {
        let py = by0 + ly;
        let v = (ly as f32 + 0.5) / bh as f32 * 2.0 - 1.0;
        for lx in 0..bw {
            let px = bx0 + lx;
            let u = (lx as f32 + 0.5) / bw as f32 * 2.0 - 1.0;
            let mut hit: Option<[u8; 3]> = None;
            if (-0.76..0.16).contains(&v) {
                let half_w = if v < -0.22 {
                    ((v + 0.76) / 0.54) * 0.25
                } else {
                    0.25 - ((v + 0.22) / 0.38) * 0.05
                };
                if u.abs() <= half_w {
                    hit = Some(if u < 0.0 { blade_light } else { blade_steel });
                }
            }
            if (0.16..0.32).contains(&v) && u.abs() <= 0.54 {
                let t = ((u + 0.54) / 1.08).clamp(0.0, 1.0);
                hit = Some(blend(p.accent, alt, t));
            }
            if (0.32..0.62).contains(&v) && u.abs() <= 0.12 {
                hit = Some(if u < 0.0 { grip_hi } else { grip_dark });
            }
            if u.abs() + (v - 0.73).abs() <= 0.16 {
                hit = Some(p.accent);
            }
            if let Some(col) = hit {
                canvas.blend_pixel(px, py, col, 0.96);
            }
        }
    }
}

/// Rasterizes `panel` as a modern frosted-glass (Glassmorphism / Apple VisionOS) RGBA UI layer
/// with transparent backdrop (filled in real time by `glass::record_glass` GPU blur shader),
/// rounded glass tab capsules, floating glowing selection bar, color-coded value pills,
/// feathered specular dividers, and razor-sharp shadowed TrueType text.
fn raster_glass(panel: &Panel, look: Look, pad_px: u32, radius_px: u32) -> PictureRgba {
    let p = palette();
    let alt = p.accent_alt();
    let (w, h) = size(panel, &look);
    let px = |v: u32| look.px(v);
    let card_w = px(w).max(1);
    let card_h = px(h).max(1);
    let full_w = card_w + 2 * pad_px;
    let full_h = card_h + 2 * pad_px;
    let mut canvas = RgbaCanvas::new(full_w, full_h);

    let ox = pad_px;
    let oy = pad_px;
    let cell_w = px(CELL_W).max(1);
    let cell_h = px(GLYPH_H).max(1);
    let max_text_x = ox + px(look.margin + u32::from(panel.columns) * CELL_W);

    // Subtle top ambient glass luminosity gradient across the header region of the card.
    let top_wash_h = px(84).min(card_h / 3);
    canvas.fill_round_vgrad(
        ox as f32 + 1.0,
        oy as f32 + 1.0,
        (ox + card_w) as f32 - 1.0,
        (oy + top_wash_h) as f32,
        (radius_px as f32 - 1.0).max(4.0),
        [0xd8, 0xee, 0xff],
        [0x80, 0xc8, 0xff],
        0.075,
        0.0,
    );

    let mut y = top(panel, &look);
    let mut plain_zebra = 0u32;

    for row in &panel.rows {
        let rh = row_height(&row.band, &look);
        let y0 = oy + px(y);
        let y1 = oy + px(y + rh);
        let content_l = ox + px(look.margin.saturating_sub(6));
        let content_r = ox + card_w.saturating_sub(px(look.margin.saturating_sub(6)));

        match &row.band {
            Band::Title => {
                // Soft cyan -> rose ambient aurora tint across the header bar.
                canvas.fill_round_hgrad(
                    (ox + px(14)) as f32,
                    (y0 + px(2)) as f32,
                    (ox + card_w.saturating_sub(px(14))) as f32,
                    (y1.saturating_sub(px(4))) as f32,
                    px(12) as f32,
                    alt,
                    p.accent,
                    0.075,
                );
                // Vector DaggerPort frosted emblem when title leaves columns 0..3 open.
                if row.spans.first().is_some_and(|s| s.column >= 3) {
                    let bh = y1.saturating_sub(y0).saturating_sub(px(10)).max(14);
                    let bw = bh.min(px(2 * CELL_W));
                    let bx = ox + px(look.margin);
                    let by = y0 + y1.saturating_sub(y0).saturating_sub(bh) / 2;
                    draw_dagger_emblem_rgba(&mut canvas, bx, by, bw, bh, p);
                }
                // Right-aligned header pill badge (for span at column >= 40).
                let text_y = oy + px(y + rh.saturating_sub(GLYPH_H) / 2);
                for span in &row.spans {
                    let sx = ox + px(look.margin + u32::from(span.column) * CELL_W);
                    if span.column >= 40 && !span.text.is_empty() {
                        let tw = span.text.chars().count() as u32 * cell_w;
                        let px_pad = px(10).max(6);
                        let py_pad = px(4).max(3);
                        let bx0 = sx.saturating_sub(px_pad) as f32;
                        let bx1 = (sx + tw + px_pad).min(content_r) as f32;
                        let by0 = text_y.saturating_sub(py_pad) as f32;
                        let by1 = (text_y + cell_h + py_pad) as f32;
                        let br = ((by1 - by0) * 0.48).max(6.0);
                        canvas.fill_round_hgrad(bx0, by0, bx1, by1, br, alt, p.accent, 0.16);
                        canvas.stroke_round_rect(bx0, by0, bx1, by1, br, 1.1, [0xd8, 0xf8, 0xff], p.accent, 0.48, 0.25);
                    }
                    canvas.draw_text_at(
                        sx,
                        text_y,
                        cell_w,
                        cell_h,
                        max_text_x,
                        true,
                        &span.text,
                        tone(span.tone),
                        true,
                        look.scale,
                    );
                }
                // Luminous feathered cyan -> rose accent hairline beneath the header.
                canvas.fill_feathered_rule(
                    ox + px(look.margin),
                    ox + card_w.saturating_sub(px(look.margin)),
                    y1.saturating_sub(px(1).max(1)),
                    px(2).max(1),
                    alt,
                    p.accent,
                    0.52,
                );
                y += rh;
                continue;
            }
            Band::Tabs { items, active } => {
                let track_l = content_l as f32;
                let track_r = content_r as f32;
                let track_t = (y0 + px(4)) as f32;
                let track_b = (y1.saturating_sub(px(4))) as f32;
                let track_r_rad = ((track_b - track_t) * 0.42).max(8.0);
                // Recessed smoked glass segmented track.
                canvas.fill_round_vgrad(
                    track_l,
                    track_t,
                    track_r,
                    track_b,
                    track_r_rad,
                    [0x04, 0x07, 0x10],
                    [0x09, 0x0e, 0x1c],
                    0.46,
                    0.34,
                );
                canvas.stroke_round_rect(
                    track_l,
                    track_t,
                    track_r,
                    track_b,
                    track_r_rad,
                    1.0,
                    [0x90, 0xb8, 0xe8],
                    [0xff, 0xff, 0xff],
                    0.12,
                    0.22,
                );

                if !items.is_empty() {
                    let count = items.len() as f32;
                    let pad_in = (px(3).max(2)) as f32;
                    let inner_w = (track_r - track_l - 2.0 * pad_in).max(1.0);
                    let seg_w = inner_w / count;
                    for (idx, item) in items.iter().enumerate() {
                        let sx0 = track_l + pad_in + idx as f32 * seg_w;
                        let sx1 = sx0 + seg_w;
                        let is_act = idx == *active;
                        if is_act {
                            let sy0 = track_t + pad_in;
                            let sy1 = track_b - pad_in;
                            let pill_r = ((sy1 - sy0) * 0.42).max(6.0);
                            // Frosted floating active glass capsule + top specular bevel + glowing cyan/rose underline.
                            canvas.fill_round_hgrad(
                                sx0 + 1.0,
                                sy0,
                                sx1 - 1.0,
                                sy1,
                                pill_r,
                                blend(p.surface_hover, alt, 0.40),
                                blend(p.surface_hover, p.accent, 0.36),
                                0.72,
                            );
                            canvas.stroke_round_rect(
                                sx0 + 1.0,
                                sy0,
                                sx1 - 1.0,
                                sy1,
                                pill_r,
                                1.15,
                                [0xe8, 0xf8, 0xff],
                                alt,
                                0.58,
                                0.22,
                            );
                            // Glowing bottom indicator pill inside the active tab.
                            let bar_w = (seg_w * 0.36).max(22.0);
                            let bx0 = (sx0 + sx1 - bar_w) * 0.5;
                            let bar_h = (px(2).max(2)) as f32;
                            canvas.fill_round_hgrad(
                                bx0,
                                sy1 - bar_h - 1.0,
                                bx0 + bar_w,
                                sy1 - 1.0,
                                bar_h * 0.5,
                                alt,
                                p.accent,
                                0.92,
                            );
                        }
                        let text_px_w = item.chars().count() as u32 * cell_w;
                        let tx = ((sx0 + sx1) * 0.5 - text_px_w as f32 * 0.5).max(sx0 + 2.0) as u32;
                        let ty = ((track_t + track_b) * 0.5 - cell_h as f32 * 0.5).round() as u32;
                        let tc = if is_act { [0xff, 0xff, 0xff] } else { blend(p.fg_muted, p.fg, 0.15) };
                        canvas.draw_text_at(tx, ty, cell_w, cell_h, sx1 as u32, is_act, item, tc, true, look.scale);
                    }
                }
                y += rh;
                continue;
            }
            Band::Rule => {
                plain_zebra = 0;
                let line_y = oy + px(y + rh / 2);
                canvas.fill_feathered_rule(
                    ox + px(look.margin),
                    ox + card_w.saturating_sub(px(look.margin)),
                    line_y,
                    px(1).max(1),
                    [0xd8, 0xec, 0xff],
                    [0x80, 0xc8, 0xff],
                    0.22,
                );
                y += rh;
                continue;
            }
            Band::Selected => {
                plain_zebra += 1;
                let pad_y = (px(1).max(1)) as f32;
                let rad = (px(9).max(6)) as f32;
                let (rx0, ry0, rx1, ry1) = (content_l as f32, y0 as f32 + pad_y, content_r as f32, y1 as f32 - pad_y);
                // Elevated frosted-glass selection capsule with cyan->rose luminous tint.
                canvas.fill_round_hgrad(
                    rx0,
                    ry0,
                    rx1,
                    ry1,
                    rad,
                    blend(p.surface_hover, alt, 0.34),
                    blend(p.surface_hover, p.accent, 0.28),
                    0.62,
                );
                canvas.stroke_round_rect(
                    rx0,
                    ry0,
                    rx1,
                    ry1,
                    rad,
                    1.15,
                    [0xd0, 0xf2, 0xff],
                    blend(alt, p.accent, 0.5),
                    0.48,
                    0.22,
                );
                // Glowing rounded vertical accent indicator pill on the left edge.
                let bar_w = (px(4).max(3)) as f32;
                let bar_ins = (px(4).max(3)) as f32;
                canvas.fill_round_vgrad(
                    rx0 + bar_ins,
                    ry0 + bar_ins,
                    rx0 + bar_ins + bar_w,
                    ry1 - bar_ins,
                    bar_w * 0.5,
                    alt,
                    p.accent,
                    0.96,
                    0.92,
                );
            }
            Band::Plain => {
                plain_zebra += 1;
                // Subtle alternating glass tint on option rows (those carrying a right-hand value span).
                let is_option_row = row.spans.iter().any(|s| s.column >= 40);
                if is_option_row && plain_zebra % 2 == 0 {
                    let rad = (px(7).max(4)) as f32;
                    canvas.fill_round_hgrad(
                        content_l as f32,
                        (y0 + 1) as f32,
                        content_r as f32,
                        (y1.saturating_sub(1)) as f32,
                        rad,
                        [0xff, 0xff, 0xff],
                        [0xc8, 0xe4, 0xff],
                        0.032,
                    );
                }
            }
            Band::Bars(_) | Band::Head | Band::Meter { .. } => {}
        }

        // Draw row spans + automatic rounded glass value pills for right-column option values!
        let selected_row = row.band == Band::Selected;
        let text_y = oy + px(y + rh.saturating_sub(GLYPH_H) / 2);
        for span in &row.spans {
            if span.text.is_empty() {
                continue;
            }
            let sx = ox + px(look.margin + u32::from(span.column) * CELL_W);
            let is_value_pill = span.column >= 40
                && matches!(row.band, Band::Plain | Band::Selected)
                && !span.text.starts_with('[');

            if is_value_pill {
                let tw = span.text.chars().count() as u32 * cell_w;
                let pad_x = px(8).max(5);
                let pad_y = px(3).max(2);
                let bx0 = sx.saturating_sub(pad_x) as f32;
                let bx1 = (sx + tw + pad_x).min(content_r.saturating_sub(px(4))) as f32;
                let by0 = text_y.saturating_sub(pad_y) as f32;
                let by1 = (text_y + cell_h + pad_y).min(y1.saturating_sub(1)) as f32;
                let br = ((by1 - by0) * 0.46).max(5.0);
                let (fill_c, rim_c, fill_a, rim_a) = match span.tone {
                    Tone::Now => (p.ok, p.ok, if selected_row { 0.24 } else { 0.14 }, 0.48),
                    Tone::Value => (alt, alt, if selected_row { 0.26 } else { 0.14 }, 0.50),
                    Tone::Fixed | Tone::Later => (p.warn, p.warn, if selected_row { 0.24 } else { 0.14 }, 0.48),
                    Tone::Rgb(c) => (c, c, 0.20, 0.45),
                    _ => ([0xd8, 0xe8, 0xff], [0xd8, 0xe8, 0xff], if selected_row { 0.13 } else { 0.065 }, 0.22),
                };
                canvas.fill_round_hgrad(bx0, by0, bx1, by1, br, fill_c, blend(fill_c, [0x08, 0x0e, 0x1a], 0.35), fill_a);
                canvas.stroke_round_rect(bx0, by0, bx1, by1, br, 1.0, [0xff, 0xff, 0xff], rim_c, rim_a * 0.75, rim_a);
            }

            let bold = selected_row || span.tone == Tone::Heading || (is_value_pill && span.tone != Tone::Dim);
            let colour = if selected_row && span.tone == Tone::Text {
                [0xff, 0xff, 0xff]
            } else if is_value_pill && span.tone == Tone::Value {
                blend(alt, [0xff, 0xff, 0xff], 0.45)
            } else {
                tone(span.tone)
            };
            canvas.draw_text_at(sx, text_y, cell_w, cell_h, max_text_x, bold, &span.text, colour, true, look.scale);
        }

        y += rh;
    }

    PictureRgba { width: full_w, height: full_h, pixels: canvas.pixels }
}

/// Fetches and rasterizes the frosted-glass RGBA UI layer for `Place::Middle` only when changed.
fn picture_glass(
    drawn: u64,
    width: u32,
    height: u32,
) -> Option<(u64, PictureRgba, u32, u32, f32)> {
    let (number, panel) = {
        let slot = SLOTS[Place::Middle as usize].panel.lock().unwrap_or_else(|e| e.into_inner());
        let (number, panel) = slot.as_ref()?;
        if *number == drawn {
            return None;
        }
        (*number, panel.clone())
    };
    let (look, pad_px, radius_px) = glass_look(&panel, width, height)?;
    let pic = raster_glass(&panel, look, pad_px, radius_px);
    let blur_px = (15.0 * look.scale).clamp(8.0, 26.0);
    Some((number, pic, pad_px, radius_px, blur_px))
}

/// How a back buffer's texel is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Texel {
    Rgba8,
    Bgra8,
    Rgb10a2,
    /// Four half floats; the colours are made linear.
    Rgba16f,
}

impl Texel {
    pub(crate) fn bytes(self) -> usize {
        if self == Texel::Rgba16f { 8 } else { 4 }
    }
}

/// An f32 in [0, 1] as an IEEE half (normal values and zero only).
fn half(v: f32) -> u16 {
    if v <= 0.0 {
        return 0;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exp <= 0 {
        return 0;
    }
    ((exp as u16) << 10) | ((bits >> 13) & 0x3FF) as u16
}

/// Writes `picture` into `to`, rows `pitch` bytes apart, as `texel`s.
/// The colours are display values: stored as they are in the eight- and
/// ten-bit formats (which the title's frame fills with display values),
/// made linear for the float one.
///
/// # Safety
/// `to` must be writable for `pitch * picture.height` bytes, and `pitch`
/// at least `picture.width * texel.bytes()`.
pub(crate) unsafe fn encode(picture: &Picture, texel: Texel, to: *mut u8, pitch: usize) {
    let pq = (texel == Texel::Rgb10a2 && crate::hdr::hdr_active()).then(crate::hdr::paper_white);
    let mut pq_cache: std::collections::HashMap<[u8; 3], u32> = std::collections::HashMap::new();
    let linear = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    for y in 0..picture.height as usize {
        let row = &picture.pixels[y * picture.width as usize..(y + 1) * picture.width as usize];
        // SAFETY: inside the caller's rows.
        let out = unsafe { to.add(y * pitch) };
        for (x, &[r, g, b]) in row.iter().enumerate() {
            // SAFETY: as above; `x` is below the width.
            unsafe {
                match texel {
                    Texel::Rgba8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([r, g, b, 255]),
                    Texel::Bgra8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([b, g, r, 255]),
                    Texel::Rgb10a2 => {
                        let ten = |v: u8| u32::from(v) * 1023 / 255;
                        let v = match pq {
                            Some(white) => *pq_cache
                                .entry([r, g, b])
                                .or_insert_with(|| crate::hdr::pq_word([r, g, b], white)),
                            None => ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30,
                        };
                        out.add(4 * x).cast::<u32>().write_unaligned(v);
                    }
                    Texel::Rgba16f => {
                        let v = [half(linear(r)), half(linear(g)), half(linear(b)), half(1.0)];
                        out.add(8 * x).cast::<[u16; 4]>().write_unaligned(v);
                    }
                }
            }
        }
    }
}

/// The panel to draw at `place`: its number, its picture and the look it
/// was drawn with (`look_of` gives it, or none if the panel does not fit),
/// unless it is the one numbered `drawn`. Drawn outside the place's lock,
/// which [`show`] takes.
fn picture(place: Place, drawn: u64, look_of: impl FnOnce(&Panel) -> Option<Look>) -> Option<(u64, Picture, Look)> {
    let (number, panel) = {
        let panel = SLOTS[place as usize].panel.lock().unwrap_or_else(|e| e.into_inner());
        let (number, panel) = panel.as_ref()?;
        if *number == drawn {
            return None;
        }
        (*number, panel.clone())
    };
    let look = look_of(&panel)?;
    Some((number, raster(&panel, look), look))
}

pub(crate) use copy::record;
use copy::{CornerOutput, Prepared, prepare_corner};

/// The copy of the drawn panel into the back buffer (D3D12).
mod copy {
    use std::sync::Mutex;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{
        Look, PLACES, Panel, Picture, Place, SLOTS, Texel, encode, glass, perf, picture, picture_glass, raster, scale,
        size,
    };

    /// A place's drawn panel: an upload buffer laid out as a texture of the
    /// back buffer's format, for one output, and the number of the panel in
    /// it. A changed panel is drawn into a new buffer; the one before lives
    /// on with the lists that copy from it.
    struct Drawn {
        output: (u32, u32, i32),
        panel: Option<Prepared>,
        number: u64,
    }

    pub(super) type CornerOutput = (u32, u32, DXGI_FORMAT);

    #[derive(Clone)]
    pub(super) struct Prepared {
        buffer: ID3D12Resource,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        inset: u32,
    }

    /// Between the corner's panel and the output's edges, before scaling.
    const CORNER_INSET: u32 = 16;

    /// The scale the corner's panel is drawn at: the monitor's scale for
    /// text (its DPI over 96) times how much the picture is stretched into
    /// the window, so that the panel is as large on the screen as the
    /// system's setting asks of text. At 96 DPI it is 3/4: the font's lines
    /// are 18 pixels, a little above the system's own text. In eighths, so
    /// that the panel's edges fall the same from one drawing to the next.
    fn corner_scale(back_height: u32) -> f32 {
        const AT_96_DPI: f32 = 0.75;
        let (dpi, client_height) = crate::host::shown_dpi().unwrap_or((96, back_height));
        let stretch = if client_height > 0 { back_height as f32 / client_height as f32 } else { 1.0 };
        ((dpi as f32 / 96.0 * AT_96_DPI * stretch * 8.0).round() / 8.0).clamp(0.5, 4.0)
    }

    static DRAWN: [Mutex<Option<Drawn>>; 3] = [const { Mutex::new(None) }; 3];

    fn texel(format: DXGI_FORMAT) -> Option<Texel> {
        Some(match format {
            DXGI_FORMAT_R8G8B8A8_UNORM => Texel::Rgba8,
            DXGI_FORMAT_B8G8R8A8_UNORM => Texel::Bgra8,
            DXGI_FORMAT_R10G10B10A2_UNORM => Texel::Rgb10a2,
            DXGI_FORMAT_R16G16B16A16_FLOAT => Texel::Rgba16f,
            _ => return None,
        })
    }

    fn corner_look(panel: &Panel, width: u32, height: u32) -> Option<Look> {
        let look = Look::corner(corner_scale(height));
        let (w, h) = size(panel, &look);
        (look.px(w + 2 * CORNER_INSET) <= width && look.px(h + 2 * CORNER_INSET) <= height).then_some(look)
    }

    fn prepare(
        host: &crate::host::Host,
        picture: &Picture,
        format: DXGI_FORMAT,
        texel: Texel,
        inset: u32,
    ) -> Option<Prepared> {
        let pitch = (u64::from(picture.width) * texel.bytes() as u64)
            .next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
        let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, pitch * u64::from(picture.height))?;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: format,
                Width: picture.width,
                Height: picture.height,
                Depth: 1,
                RowPitch: pitch as u32,
            },
        };
        // SAFETY: the new mapped buffer holds pitch bytes for each row.
        unsafe { encode(picture, texel, data, pitch as usize) };
        Some(Prepared { buffer, footprint, inset })
    }

    pub(super) fn prepare_corner(panel: &Panel, (width, height, format): CornerOutput) -> Option<Prepared> {
        let host = crate::host::host()?;
        let look = corner_look(panel, width, height)?;
        let picture = raster(panel, look);
        prepare(host, &picture, format, texel(format)?, look.px(CORNER_INSET))
    }

    /// Records into `list` the copies of the panels shown into `back` (in
    /// the copy-destination state, `width` x `height` of `format`), drawing
    /// a panel first if it changed. Returns the buffers copied from, which
    /// the caller keeps until the list has run; `None` if nothing was
    /// recorded.
    pub(crate) fn record(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
    ) -> Option<Vec<ID3D12Resource>> {
        let texel = texel(format)?;
        let buffers: Vec<ID3D12Resource> = PLACES
            .iter()
            .filter(|&&place| SLOTS[place as usize].shown.load(std::sync::atomic::Ordering::Acquire))
            .filter_map(|&place| record_one(host, list, back, format, texel, width, height, place))
            .collect();
        (!buffers.is_empty()).then_some(buffers)
    }

    /// [`record`] for the panel at `place`.
    #[allow(clippy::too_many_arguments)]
    fn record_one(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        texel: Texel,
        width: u32,
        height: u32,
        place: Place,
    ) -> Option<ID3D12Resource> {
        if place == Place::Middle {
            let drawn = glass::drawn_number(width, height, format);
            let (number, updated, pad_px, radius_px, blur_px) = match picture_glass(drawn, width, height) {
                Some((n, pic, pad, rad, blur)) => (n, Some(pic), pad as f32, rad as f32, blur),
                None => (drawn, None, 0.0, 0.0, 0.0),
            };
            if let Some(res) = glass::record_glass(
                host, list, back, format, width, height, number, updated, pad_px, radius_px, blur_px,
            ) {
                return Some(res);
            }
            // Fall back cleanly to opaque copy if the glass shader/PSO is unavailable.
        }
        if place == Place::Corner && perf::off_present() {
            let ready = perf::drawn((width, height, format))?;
            return record_prepared(list, back, width, height, place, &ready);
        }
        let mut drawn = DRAWN[place as usize].lock().unwrap_or_else(|e| e.into_inner());
        let output = (width, height, format.0);
        if drawn.as_ref().is_some_and(|d| d.output != output) {
            *drawn = None;
        }
        let d = drawn.get_or_insert_with(|| Drawn { output, panel: None, number: 0 });
        let look_of = |panel: &Panel| match place {
            Place::Middle => {
                let s = scale(panel, width, height);
                (s > 0).then(|| Look::menu(s))
            }
            Place::Corner | Place::Top => corner_look(panel, width, height),
        };
        if let Some((number, picture, look)) = picture(place, d.number, look_of) {
            let inset = if place == Place::Middle { 0 } else { look.px(CORNER_INSET) };
            d.panel = Some(prepare(host, &picture, format, texel, inset)?);
            d.number = number;
        }
        record_prepared(list, back, width, height, place, d.panel.as_ref()?)
    }

    fn record_prepared(
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        width: u32,
        height: u32,
        place: Place,
        panel: &Prepared,
    ) -> Option<ID3D12Resource> {
        let Prepared { buffer, footprint, inset } = panel;
        let inset = *inset;
        let f = footprint.Footprint;
        if f.Width + inset > width || f.Height + inset > height {
            return None;
        }
        // DaggerPort distinct screen placement:
        // - F9 Performance HUD (`Corner`): docked cleanly in the top-right corner.
        // - Startup banner (`Top`): centered along the top edge.
        let drawer_inset = (width / 48).clamp(16, 48).min(width.saturating_sub(f.Width));
        let (x, y) = match place {
            Place::Middle => (width.saturating_sub(f.Width + drawer_inset), (height - f.Height) / 2),
            Place::Corner => (width.saturating_sub(f.Width + inset), inset),
            Place::Top => ((width - f.Width) / 2, inset),
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(back) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: an open list; the back buffer is a copy destination and
        // holds the footprint at (x, y); the caller keeps the buffer until
        // the list has run.
        unsafe { list.CopyTextureRegion(&to, x, y, 0, &from, None) };
        Some(buffer.clone())
    }
}

#[cfg(test)]
mod theme_tests {
    use super::OverlayPalette;

    #[test]
    fn overlay_palette_parses_presets_and_token_overrides() {
        assert_eq!(OverlayPalette::parse("ember"), OverlayPalette::EMBER);
        assert_eq!(OverlayPalette::parse("paper"), OverlayPalette::PAPER);
        assert_eq!(OverlayPalette::parse("ink"), OverlayPalette::INK);
        assert_eq!(OverlayPalette::parse("unknown"), OverlayPalette::DAGGER);

        let custom = OverlayPalette::parse("obsidian;accent=#ff5500;bg=#101010;ok=#00ff88");
        assert_eq!(custom.bg, [0x10, 0x10, 0x10]);
        assert_eq!(custom.accent, [0xff, 0x55, 0x00]);
        assert_eq!(custom.ok, [0x00, 0xff, 0x88]);
        assert_eq!(custom.fg, OverlayPalette::OBSIDIAN.fg);
    }

    #[test]
    fn glass_raster_draws_tabs_selection_and_value_pills() {
        use super::{Band, Look, Panel, Row, Span, Tone, raster_glass};
        let panel = Panel {
            columns: 76,
            rows: vec![
                Row {
                    band: Band::Title,
                    spans: vec![
                        Span { column: 3, text: "DAGGERPORT".into(), tone: Tone::Heading },
                        Span { column: 60, text: "F10  CONTROL".into(), tone: Tone::Value },
                    ],
                },
                Row {
                    band: Band::Tabs {
                        items: vec!["Display".into(), "Graphics".into(), "World".into(), "Advanced".into()],
                        active: 1,
                    },
                    spans: vec![],
                },
                Row { band: Band::Rule, spans: vec![] },
                Row {
                    band: Band::Selected,
                    spans: vec![
                        Span { column: 2, text: "Upscaler".into(), tone: Tone::Text },
                        Span { column: 50, text: "<  dlss  >".into(), tone: Tone::Now },
                    ],
                },
                Row {
                    band: Band::Plain,
                    spans: vec![
                        Span { column: 2, text: "Frame generation".into(), tone: Tone::Text },
                        Span { column: 52, text: "2x".into(), tone: Tone::Value },
                    ],
                },
            ],
        };
        let pic = raster_glass(&panel, Look::glass(1.0), 24, 18);
        assert!(pic.width > 900 && pic.height > 180);
        // Outer shadow pad corner must remain fully transparent so GPU backdrop blur shows cleanly.
        assert_eq!(pic.pixels[0][3], 0);
        // Interior UI pixels must contain visible alpha-blended tabs, pills, and glyphs.
        let visible = pic.pixels.iter().filter(|p| p[3] > 20).count();
        assert!(visible > 20_000, "expected rich glass UI coverage, got {visible}");
    }
}
