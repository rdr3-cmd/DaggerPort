//! Interactive Frosted-Glass F10 Control Center (`dagger_gpu::overlay`).
//!
//! Organizes every runtime setting into four clean categories (`Display`,
//! `Graphics`, `World`, `Advanced`), applies changes live to both the layer
//! (`ours`) and the title's settings manager (`QUEUED`), and persists every
//! change atomically to `settings.ini`.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use dagger_game::settings::{Target, When};
use dagger_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use super::{Opt, Pick, QUEUED, State, ours, save, state};

const COLUMNS: u16 = 76;
const VISIBLE_ROWS: usize = 12;

const TAB_NAMES: [&str; 4] = ["Display", "Graphics", "World", "Advanced"];

// Gamepad button masks (matching `modules::gameinput`).
const PAD_MENU: u32 = 0x1;
const PAD_B: u32 = 0x8;
const PAD_Y: u32 = 0x20;
const PAD_UP: u32 = 0x40;
const PAD_DOWN: u32 = 0x80;
const PAD_LEFT: u32 = 0x100;
const PAD_RIGHT: u32 = 0x200;
const PAD_LB: u32 = 0x400;
const PAD_RB: u32 = 0x800;

// Win32 virtual keys.
const VK_BACK: u8 = 0x08;
const VK_TAB: u8 = 0x09;
const VK_ESCAPE: u8 = 0x1B;
const VK_LEFT: u8 = 0x25;
const VK_UP: u8 = 0x26;
const VK_RIGHT: u8 = 0x27;
const VK_DOWN: u8 = 0x28;
const VK_F10: u8 = 0x79;

const REPEAT_DELAY: Duration = Duration::from_millis(340);
const REPEAT_RATE: Duration = Duration::from_millis(75);
const LIVE_REFRESH: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavAction {
    Up,
    Down,
    Left,
    Right,
}

struct MenuState {
    open: bool,
    tab: usize,
    cursors: [usize; 4],
    scrolls: [usize; 4],
    f10_held: bool,
    close_held: bool,
    prev_tab_held: bool,
    next_tab_held: bool,
    reset_held: bool,
    held_nav: Option<NavAction>,
    next_repeat: Instant,
    last_refresh: Instant,
    flash: Option<(String, Instant)>,
}

impl Default for MenuState {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            open: false,
            tab: 0,
            cursors: [0; 4],
            scrolls: [0; 4],
            f10_held: false,
            close_held: false,
            prev_tab_held: false,
            next_tab_held: false,
            reset_held: false,
            held_nav: None,
            next_repeat: now,
            last_refresh: now,
            flash: None,
        }
    }
}

static MENU: Mutex<Option<MenuState>> = Mutex::new(None);

/// Maps each `SETTINGS` key into one of the 4 F10 Glass UI categories, returning
/// `(tab_index, sort_priority)` so the most impactful controls sit at the top.
fn category_for(key: &str) -> (usize, usize) {
    const DISPLAY: &[&str] = &[
        "display_mode",
        "hdr",
        "frame_rate",
        "upscaler",
        "upscaler_mode",
        "upscaler_sharpening",
        "upscaler_sharpener",
        "ray_reconstruction",
        "frame_generation",
        "frame_generator",
        "reflex",
        "first_person",
        "gamma",
        "sync_interval",
    ];
    if let Some(pos) = DISPLAY.iter().position(|&k| k == key) {
        return (0, pos);
    }

    const GRAPHICS: &[&str] = &[
        "lighting_quality",
        "global_illumination_quality",
        "directional_shadow_quality",
        "local_shadow_quality",
        "shadow_soft_shadows",
        "shadow_long_shadows",
        "shadow_grass_shadows",
        "shadow_alpha_shadow_quality",
        "shadow_alpha_tinted_shadows",
        "shadow_particle_shadows",
        "directional_screen_space_shadow_quality",
        "world_height_shadow_quality",
        "rt_directional_shadows",
        "rt_local_shadows",
        "rt_lod_light_shadows",
        "rt_dynamic_shadows",
        "reflection_quality",
        "mirror_quality",
        "ssro_sample_count",
        "volumetrics_quality",
        "volumetrics_lighting_quality",
        "volumetrics_raymarch_resolution_unclamped",
        "water_quality",
        "water_lighting_quality",
        "water_reflection_ssr",
        "water_reflection_res_x",
        "water_reflection_res_y",
        "water_simulation_quality",
        "water_surface_wave_sim_quality",
        "water_tessellation_quality",
        "subsurface_scatter_quality",
        "alpha_transmission",
        "particle_quality",
        "taa",
        "motion_blur",
        "motion_blur_limit",
        "motion_blur_scale",
        "depth_of_field",
        "vignette",
        "aim_vignette",
        "dark_edges",
        "heat_haze",
        "timecycle_quality",
    ];
    if let Some(pos) = GRAPHICS.iter().position(|&k| k == key) {
        return (1, pos);
    }

    const WORLD: &[&str] = &[
        "texture_detail",
        "draw_scale",
        "crowd_density",
        "traffic_density",
        "lod_scale",
        "grass_lod",
        "tree_quality",
        "tree_tessellation_enabled",
        "imposter_quality",
        "ped_max_texture_quality",
        "ped_prop_max_texture_quality",
        "hair_simulation_quality",
        "hair_gpu_memory_budget",
        "fur_display_quality",
        "vehicle_lod_bias",
        "vehicle_max_texture_quality",
        "vehicle_hd_count",
        "weapon_max_texture_quality",
        "damage_models_enabled",
        "decal_quality",
        "deepsurface_quality",
        "pom_quality",
        "tessellation",
        "texture_streaming_quality",
        "max_tex_upgrades_per_frame",
        "manual_mip_bias",
        "small_cull_threshold",
    ];
    if let Some(pos) = WORLD.iter().position(|&k| k == key) {
        return (2, pos);
    }

    (3, usize::MAX)
}

/// Indices into `state.opts` belonging to `tab`, sorted cleanly.
fn tab_items(opts: &[Opt], tab: usize) -> Vec<usize> {
    let mut items: Vec<(usize, usize)> = opts
        .iter()
        .enumerate()
        .filter(|(_, o)| !o.def.at_launch() && !o.def.ini_only())
        .filter_map(|(idx, o)| {
            let (t, prio) = category_for(o.def.key);
            (t == tab).then_some((prio, idx))
        })
        .collect();
    items.sort_by_key(|&(prio, idx)| (prio, idx));
    items.into_iter().map(|(_, idx)| idx).collect()
}

/// Cycles `pick` through `None (default) -> Some(0) -> ... -> Some(n-1)` with wrap-around.
fn step_pick(pick: Pick, count: usize, delta: isize) -> Pick {
    if count == 0 {
        return None;
    }
    let total = (count + 1) as isize;
    let cur = match pick {
        None => 0isize,
        Some(i) => (i + 1) as isize,
    };
    let next = (cur + delta).rem_euclid(total);
    if next == 0 { None } else { Some((next - 1) as usize) }
}

/// Applies `to` to `s.opts[opt_idx]`, saves to `settings.ini`, and queues/applies live.
fn apply_change(s: &mut State, opt_idx: usize, to: Pick) -> String {
    let opt = &mut s.opts[opt_idx];
    if opt.env.is_some() {
        return format!("Locked by {}", opt.def.env.unwrap_or("ENV"));
    }
    if opt.wanted == to {
        return String::new();
    }
    let def = opt.def;
    opt.wanted = to;

    let file_val = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, file_val, def.page);
    let saved_ok = match save(&s.path, &s.file.text()) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("settings: could not save {} to {} ({e})", def.key, s.path.display());
            false
        }
    };

    let live_effect = !matches!(def.when, When::Start(_));
    if live_effect {
        if def.target.in_block() {
            if s.live {
                opt.queued = Some(to);
                QUEUED.store(true, std::sync::atomic::Ordering::Release);
            }
        } else {
            opt.running = to;
            ours(def.target, to.map(|i| def.choices[i].value));
        }
    }

    let label = def.label;
    if !saved_ok {
        format!("{label}: applied (settings.ini write failed)")
    } else if !live_effect {
        format!("{label}: saved for next launch")
    } else if def.target.in_block() && !s.live {
        format!("{label}: saved for next launch")
    } else {
        format!("{label} -> {file_val} (saved)")
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let take = max_chars.saturating_sub(3);
    let mut out: String = text.chars().take(take).collect();
    out.push_str("...");
    out
}

fn wrap_lines(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut truncated = false;
    for word in text.split_whitespace() {
        let wlen = word.chars().count();
        if cur.is_empty() {
            cur.push_str(&truncate(word, width));
        } else if cur.chars().count() + 1 + wlen <= width {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(std::mem::take(&mut cur));
            if lines.len() >= max_lines {
                truncated = true;
                break;
            }
            cur.push_str(&truncate(word, width));
        }
    }
    if !cur.is_empty() && lines.len() < max_lines {
        lines.push(cur);
    }
    if truncated && let Some(last) = lines.last_mut() {
        let take = width.saturating_sub(3);
        let trimmed: String = last.chars().take(take).collect();
        *last = format!("{}...", trimmed.trim_end());
    }
    while lines.len() < max_lines {
        lines.push(String::new());
    }
    lines
}

fn value_tone(opt: &Opt) -> Tone {
    if opt.env.is_some() {
        return Tone::Fixed;
    }
    if opt.wanted != opt.running && opt.queued.is_none() {
        return Tone::Later;
    }
    let Some(pick) = opt.wanted else {
        return Tone::Dim;
    };
    let txt = opt.def.choices[pick].text.to_ascii_lowercase();
    match txt.as_str() {
        "off" | "0" | "windowed" => Tone::Dim,
        "on" | "boost" | "full" | "dlss" | "fsr" | "xess" | "borderless" | "2x" | "3x" | "4x"
        | "high" | "ultra" | "native" | "ultra quality" | "quality" => Tone::Now,
        _ => Tone::Value,
    }
}

fn format_value(opt: &Opt) -> String {
    if let Some((ref env_txt, _)) = opt.env {
        return format!("ENV: {env_txt}");
    }
    let mut text = opt.text(opt.wanted);
    if opt.wanted != opt.running && opt.queued.is_none() {
        text.push_str(" *");
    }
    text
}

fn live_gpu_telemetry(opt: Option<&Opt>, tab: usize) -> String {
    if let Some(o) = opt {
        match o.def.target {
            Target::Upscaler | Target::UpscalerScale | Target::Sharpening | Target::Sharpener => {
                return format!("LIVE  {}", dagger_gpu::dlss::status());
            }
            Target::FrameGeneration | Target::FrameGenerator => {
                return format!("LIVE  {}", dagger_gpu::dlssfg::status());
            }
            Target::Reflex => {
                return format!("LIVE  {}", dagger_gpu::reflex::status());
            }
            Target::RayReconstruction => {
                return format!("LIVE  {}", dagger_gpu::rr::status());
            }
            Target::TextureDetail => {
                let p = dagger_gpu::cardmem::pressure_level();
                let lvl = match p {
                    0 => "Calm",
                    1 => "Warm",
                    2 => "High",
                    _ => "Critical",
                };
                return format!("LIVE  {}  |  VRAM Pressure: {lvl}", dagger_gpu::cardmem::texture_drop_status());
            }
            _ => {}
        }
    }
    match tab {
        0 => format!("LIVE  {}  |  {}", dagger_gpu::dlss::status(), dagger_gpu::dlssfg::status()),
        2 => {
            let p = dagger_gpu::cardmem::pressure_level();
            let lvl = match p { 0 => "Calm", 1 => "Warm", 2 => "High", _ => "Critical" };
            format!("LIVE  VRAM Pressure: {lvl}  |  {}", dagger_gpu::cardmem::texture_drop_status())
        }
        _ => format!("LIVE  {}  |  {}", dagger_gpu::dlss::status(), dagger_gpu::reflex::status()),
    }
}

fn build_panel(s: &State, m: &mut MenuState) -> Panel {
    let items = tab_items(&s.opts, m.tab);
    let total = items.len();
    let cursor = &mut m.cursors[m.tab];
    let scroll = &mut m.scrolls[m.tab];
    if total == 0 {
        *cursor = 0;
        *scroll = 0;
    } else {
        *cursor = (*cursor).min(total - 1);
        if *cursor < *scroll {
            *scroll = *cursor;
        } else if *cursor >= *scroll + VISIBLE_ROWS {
            *scroll = *cursor + 1 - VISIBLE_ROWS;
        }
        let max_scroll = total.saturating_sub(VISIBLE_ROWS);
        *scroll = (*scroll).min(max_scroll);
    }
    let cur = *cursor;
    let top_row = *scroll;

    let mut rows = Vec::with_capacity(24);

    // 1) Frosted Glass Title Bar with DaggerPort emblem & F10 status badge.
    rows.push(Row {
        band: Band::Title,
        spans: vec![
            Span { column: 3, text: "DAGGERPORT".to_owned(), tone: Tone::Heading },
            Span { column: 15, text: "CONTROL CENTER".to_owned(), tone: Tone::Dim },
            Span { column: 60, text: "F10  GLASS UI".to_owned(), tone: Tone::Value },
        ],
    });

    // 2) Segmented Frosted-Glass Category Tabs.
    rows.push(Row {
        band: Band::Tabs {
            items: TAB_NAMES.iter().map(|&t| t.to_owned()).collect(),
            active: m.tab,
        },
        spans: vec![],
    });

    rows.push(Row { band: Band::Rule, spans: vec![] });

    // 3) Scrollable 12-Row Option List with Right-Aligned Glass Value Pills.
    let end = (top_row + VISIBLE_ROWS).min(total);
    for row_idx in top_row..end {
        let opt = &s.opts[items[row_idx]];
        let selected = row_idx == cur;
        let label = truncate(opt.def.label, 38);
        let raw_val = truncate(&format_value(opt), 24);
        let display_val = if selected && opt.env.is_none() {
            format!("< {raw_val} >")
        } else {
            raw_val
        };
        let val_len = display_val.chars().count() as u16;
        let val_col = (COLUMNS - 3).saturating_sub(val_len).max(42);
        rows.push(Row {
            band: if selected { Band::Selected } else { Band::Plain },
            spans: vec![
                Span { column: 2, text: label, tone: if selected { Tone::Heading } else { Tone::Text } },
                Span { column: val_col, text: display_val, tone: value_tone(opt) },
            ],
        });
    }
    for _ in (end - top_row)..VISIBLE_ROWS {
        rows.push(Row { band: Band::Plain, spans: vec![] });
    }

    rows.push(Row { band: Band::Rule, spans: vec![] });

    // 4) Live GPU Telemetry + Scroll Counter.
    let selected_opt = items.get(cur).map(|&i| &s.opts[i]);
    let counter = if total > 0 {
        format!("[{:02}/{:02}]", cur + 1, total)
    } else {
        "[00/00]".to_owned()
    };
    let tele = truncate(&live_gpu_telemetry(selected_opt, m.tab), 62);
    rows.push(Row {
        band: Band::Plain,
        spans: vec![
            Span { column: 2, text: tele, tone: Tone::Value },
            Span { column: COLUMNS - 2 - counter.len() as u16, text: counter, tone: Tone::Dim },
        ],
    });

    // 5) 2-Line Option Description.
    let about = selected_opt.map_or("Select a setting to inspect.", |o| o.def.about);
    for line in wrap_lines(about, (COLUMNS - 4) as usize, 2) {
        rows.push(Row {
            band: Band::Plain,
            spans: vec![Span { column: 2, text: line, tone: Tone::Dim }],
        });
    }

    // 6) Apply Status / Live Save Feedback Row.
    let now = Instant::now();
    if m.flash.as_ref().is_some_and(|(_, until)| now >= *until) {
        m.flash = None;
    }
    let (status_text, status_tone) = if let Some((ref msg, _)) = m.flash {
        (truncate(msg, (COLUMNS - 4) as usize), Tone::Now)
    } else if let Some(o) = selected_opt {
        if let Some(env_var) = o.env.as_ref().and(o.def.env) {
            (format!("Locked by environment variable {env_var}"), Tone::Fixed)
        } else {
            match o.def.when {
                When::Now => ("Live: takes effect immediately and saves to settings.ini".to_owned(), Tone::Now),
                When::Reset if s.live || !o.def.target.in_block() => {
                    ("Live Reset: rebuilds render targets on next frame and saves".to_owned(), Tone::Now)
                }
                When::Reset => ("Pending: saves to settings.ini for next launch".to_owned(), Tone::Later),
                When::Start(why) => (truncate(&format!("Next Launch: {why}"), (COLUMNS - 4) as usize), Tone::Later),
            }
        }
    } else {
        (String::new(), Tone::Dim)
    };
    rows.push(Row {
        band: Band::Plain,
        spans: vec![Span { column: 2, text: status_text, tone: status_tone }],
    });

    rows.push(Row { band: Band::Rule, spans: vec![] });

    // 7) Keybind Hint Bar.
    rows.push(Row {
        band: Band::Plain,
        spans: vec![Span {
            column: 2,
            text: "Up/Dn Move  |  Lt/Rt Adjust  |  Q/E Tab  |  R Default  |  F10/Esc Close".to_owned(),
            tone: Tone::Dim,
        }],
    });

    Panel { columns: COLUMNS, rows }
}

/// Polls the F10 Frosted-Glass Control Center on each input cycle.
///
/// Returns `true` while the panel is open (caller should swallow game input).
pub fn menu_poll(pad_buttons: u32, virtual_keys: &[u8]) -> bool {
    let has_vk = |vk: u8| virtual_keys.contains(&vk);
    let now = Instant::now();

    let mut menu_guard = MENU.lock().unwrap_or_else(|e| e.into_inner());
    let m = menu_guard.get_or_insert_with(MenuState::default);

    let f10_down = has_vk(VK_F10);
    let f10_edge = f10_down && !m.f10_held;
    m.f10_held = f10_down;

    if f10_edge {
        m.open = !m.open;
        if !m.open {
            overlay::hide();
            return false;
        }
        m.held_nav = None;
        m.close_held = true;
        m.last_refresh = now;
        let state_guard = state();
        if let Some(s) = state_guard.as_ref() {
            overlay::show(build_panel(s, m));
        }
        return true;
    }

    if !m.open {
        return false;
    }

    // Close via Esc, Pad B, or Pad Menu.
    let close_down = has_vk(VK_ESCAPE) || (pad_buttons & (PAD_B | PAD_MENU)) != 0;
    let close_edge = close_down && !m.close_held;
    m.close_held = close_down;
    if close_edge {
        m.open = false;
        overlay::hide();
        return false;
    }

    // Tab switching: Q / LB (prev), E / Tab / RB (next).
    let prev_tab_down = has_vk(b'Q') || (pad_buttons & PAD_LB) != 0;
    let next_tab_down = has_vk(b'E') || has_vk(VK_TAB) || (pad_buttons & PAD_RB) != 0;
    let prev_tab_edge = prev_tab_down && !m.prev_tab_held;
    let next_tab_edge = next_tab_down && !m.next_tab_held;
    m.prev_tab_held = prev_tab_down;
    m.next_tab_held = next_tab_down;

    // Reset selected option to default: R / Backspace / Pad Y.
    let reset_down = has_vk(b'R') || has_vk(VK_BACK) || (pad_buttons & PAD_Y) != 0;
    let reset_edge = reset_down && !m.reset_held;
    m.reset_held = reset_down;

    // Directional navigation with smooth repeat.
    let nav_now = if has_vk(VK_UP) || has_vk(b'W') || (pad_buttons & PAD_UP) != 0 {
        Some(NavAction::Up)
    } else if has_vk(VK_DOWN) || has_vk(b'S') || (pad_buttons & PAD_DOWN) != 0 {
        Some(NavAction::Down)
    } else if has_vk(VK_LEFT) || has_vk(b'A') || (pad_buttons & PAD_LEFT) != 0 {
        Some(NavAction::Left)
    } else if has_vk(VK_RIGHT) || has_vk(b'D') || (pad_buttons & PAD_RIGHT) != 0 {
        Some(NavAction::Right)
    } else {
        None
    };

    let nav_fire = match nav_now {
        None => {
            m.held_nav = None;
            None
        }
        Some(act) if m.held_nav != Some(act) => {
            m.held_nav = Some(act);
            m.next_repeat = now + REPEAT_DELAY;
            Some(act)
        }
        Some(act) if now >= m.next_repeat => {
            m.next_repeat = now + REPEAT_RATE;
            Some(act)
        }
        Some(_) => None,
    };

    let mut dirty = false;

    if prev_tab_edge {
        m.tab = (m.tab + TAB_NAMES.len() - 1) % TAB_NAMES.len();
        dirty = true;
    } else if next_tab_edge {
        m.tab = (m.tab + 1) % TAB_NAMES.len();
        dirty = true;
    }

    let mut state_guard = state();
    let Some(s) = state_guard.as_mut() else {
        return true;
    };

    let items = tab_items(&s.opts, m.tab);
    let total = items.len();
    if total > 0 {
        m.cursors[m.tab] = m.cursors[m.tab].min(total - 1);
        match nav_fire {
            Some(NavAction::Up) => {
                m.cursors[m.tab] = (m.cursors[m.tab] + total - 1) % total;
                dirty = true;
            }
            Some(NavAction::Down) => {
                m.cursors[m.tab] = (m.cursors[m.tab] + 1) % total;
                dirty = true;
            }
            Some(NavAction::Left) | Some(NavAction::Right) => {
                let delta = if nav_fire == Some(NavAction::Right) { 1 } else { -1 };
                let opt_idx = items[m.cursors[m.tab]];
                let next = step_pick(s.opts[opt_idx].wanted, s.opts[opt_idx].def.choices.len(), delta);
                let msg = apply_change(s, opt_idx, next);
                if !msg.is_empty() {
                    m.flash = Some((msg, now + Duration::from_secs(2)));
                }
                dirty = true;
            }
            None => {}
        }
        if reset_edge {
            let opt_idx = items[m.cursors[m.tab]];
            let msg = apply_change(s, opt_idx, None);
            if !msg.is_empty() {
                m.flash = Some((msg, now + Duration::from_secs(2)));
            }
            dirty = true;
        }
    }

    if dirty || now.duration_since(m.last_refresh) >= LIVE_REFRESH {
        m.last_refresh = now;
        overlay::show(build_panel(s, m));
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use dagger_game::settings::SETTINGS;

    #[test]
    fn every_visible_setting_belongs_to_one_glass_tab() {
        let opts: Vec<Opt> = SETTINGS
            .iter()
            .map(|def| Opt { def, wanted: None, running: None, queued: None, title: None, env: None })
            .collect();
        let mut seen = 0usize;
        for tab in 0..TAB_NAMES.len() {
            let items = tab_items(&opts, tab);
            assert!(!items.is_empty(), "tab {tab} ({}) should not be empty", TAB_NAMES[tab]);
            seen += items.len();
        }
        let expected = opts.iter().filter(|o| !o.def.at_launch() && !o.def.ini_only()).count();
        assert_eq!(seen, expected);
    }

    #[test]
    fn step_pick_cycles_default_and_choices_cleanly() {
        assert_eq!(step_pick(None, 3, 1), Some(0));
        assert_eq!(step_pick(Some(0), 3, 1), Some(1));
        assert_eq!(step_pick(Some(2), 3, 1), None);
        assert_eq!(step_pick(None, 3, -1), Some(2));
    }
}
