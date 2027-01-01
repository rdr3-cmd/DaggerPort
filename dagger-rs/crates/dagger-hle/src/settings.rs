//! The layer's settings for the title (`dagger_game::settings`): the
//! settings file beside the saves, configured through Dagger Launcher and
//! applied into the title's settings blocks at startup and on live hotkeys.
//!
//! How a value reaches the title: at the entry of every
//! `frame_settings_mgr_apply` ([`applying`]), the block the title is about
//! to make current gets every value of ours, so the boot apply has them
//! before anything reads them. What this run puts in is fixed at the start
//! for an option that takes effect at the next start. An option that takes
//! effect while the title runs is changed the way the title's menu pages
//! change a setting: at the entry of the condition of the settings
//! manager's update ([`asking`]), which the title asks every frame, a copy
//! of the current block with the new value goes to the manager's set. The set keeps it as
//! pending, which the update then commits through the apply, or, for a
//! field of the title's restart list, as restart-pending with a frame
//! reset asked for, which the render thread commits at its next frame
//! boundary before it makes the renderer's resources again
//! (`dagger_game::settings::When::Reset`).
//!
//! An option the title takes only at its start (the output size) is given
//! at the launch by its environment variable and is in neither the file nor
//! the menu (`dagger_game::settings::Setting::at_launch`).

mod file;
mod menu;

pub use menu::menu_poll;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use dagger_game::hooks::SettingsManager;
use dagger_game::settings::{BLOCK_SIZE, Kind, SETTINGS, ScreenEffect, Setting, Target, size, size_of};

/// An option's value: one of its choices, or `None`, the title's own (the
/// layer's, for one of the layer's options).
type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    /// The file's value.
    wanted: Pick,
    /// What this run puts into the title: the file's value at the start for
    /// an option that takes effect at the next start, the last one given to
    /// the title for one that takes effect at once.
    running: Pick,
    /// A change of an option that takes effect at once, waiting for the
    /// manager's next update.
    queued: Option<Pick>,
    /// The title's own value as its blocks carry it where ours is not in
    /// them (read at its first apply for every option).
    title: Option<f64>,
    /// The environment's value, when a variable fixes the option: its text
    /// and the number.
    env: Option<(String, f64)>,
}

impl Opt {
    /// The number this run writes, if any.
    fn written(&self) -> Option<f64> {
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) if matches!(self.def.target, Target::Upscaler) && self.def.choices[i].text == "off" => {
                "Game Default (TAAU)".to_owned()
            }
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// A number as its choice's text if one has it.
    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    /// The title's settings manager as the hooks found it, and whether its
    /// update is hooked (changes at once).
    manager: Option<&'static SettingsManager>,
    live: bool,
    /// The title's first apply was seen.
    applied: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// A change waits for the manager's update: the one thing the update's
/// hook reads while none does.
static QUEUED: AtomicBool = AtomicBool::new(false);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(value))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

fn parse_scale_env(text: &str, min: f64, max: f64) -> Option<f64> {
    let t = text.trim();
    let v = if let Some(pct) = t.strip_suffix('%') {
        pct.trim().parse::<f64>().ok()? / 100.0
    } else {
        t.parse::<f64>().ok()?
    };
    (v.is_finite() && (min..=max).contains(&v)).then_some(v)
}

/// The environment's value for `s`, if a variable fixes it.
fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env?;
    let text = std::env::var(var).ok()?;
    let value = match s.target {
        Target::UpscalerScale => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| (0.33..=1.0).contains(v)),
        Target::Field { .. } => text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|r| (1..=1000).contains(r))
            .map(f64::from),
        // One of the option's own values, by its text, or its number; off
        // also leaves the title's upscaler unhooked
        // (`dagger_gpu::dlss::wanted`).
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            "3" if s.target == Target::Upscaler => Some(3.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // A strength from 0 to 1, or off.
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        // DLSS sharpening filter: rcas (0) or cas (1).
        Target::Sharpener => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "rcas" => Some(0.0),
            "1" | "cas" => Some(1.0),
            _ => None,
        },
        // One of the option's own values, by its text.
        Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        Target::FrameWarp => dagger_gpu::framewarp::Mode::parse(&text).map(|m| f64::from(m as u8)),
        // The same, or the variable's numbers: 0 none, 1 or 2 one picture
        // to each frame, 3 two, 4 three.
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the title's sizes, by its text (`2560x1440`).
        Target::OutputSize { .. } => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // The levels down, 0 to 2 (0 or 1 for a switch), or one of the
        // option's own values.
        Target::TextureDetail | Target::FirstPerson => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::RayReconstruction | Target::ScreenEffect(_) | Target::Hdr => {
            match text.trim().to_ascii_lowercase().as_str() {
                "0" | "off" | "false" | "no" => Some(0.0),
                "1" | "on" | "true" | "yes" => Some(1.0),
                _ => None,
            }
        }
        Target::DisplayMode => match text.trim().to_ascii_lowercase().as_str() {
            "windowed" | "window" | "0" => Some(0.0),
            "borderless" | "borderless-fullscreen" | "borderless_fullscreen" | "fullscreen" | "exclusive" | "1" => {
                Some(1.0)
            }
            _ => None,
        },
        Target::DrawScale => parse_scale_env(&text, 0.20, 1.50),
        Target::CrowdDensity | Target::TrafficDensity => parse_scale_env(&text, 0.0, 1.50),
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use dagger_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => reflex::set(match value {
            Some(0.0) => Mode::Off,
            Some(2.0) => Mode::Boost,
            _ => Mode::On,
        }),
        Target::FrameWarp => dagger_gpu::framewarp::set_mode(dagger_gpu::framewarp::Mode::from_u8(
            value.unwrap_or(0.0) as u8,
        )),
        Target::FrameGeneration => {
            dagger_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => dagger_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => dagger_gpu::dlss::ask_scale(value.unwrap_or(0.5)),
        Target::Sharpening => dagger_gpu::sharpen::ask(value.unwrap_or(0.2)),
        Target::Sharpener => dagger_gpu::sharpen::ask_mode(value.unwrap_or(0.0) as u32),
        Target::RayReconstruction => dagger_gpu::rr::ask(value.map(|v| v != 0.0)),
        Target::FrameGenerator => dagger_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::TextureDetail => dagger_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        // Read once, at the first translation; the aim vignette by `apps/dagger` through
        // [`screen_effect_kept`].
        Target::ScreenEffect(effect) => {
            let kept = value.is_none_or(|v| v >= 0.5);
            match effect {
                ScreenEffect::DepthOfField => dagger_gpu::shader_cache::ask_depth_of_field(kept),
                ScreenEffect::Vignette => dagger_gpu::shader_cache::ask_vignette(kept),
                ScreenEffect::DarkEdges => dagger_gpu::shader_cache::ask_dark_edges(kept),
                ScreenEffect::HeatHaze => dagger_gpu::shader_cache::ask_heat_haze(kept),
                ScreenEffect::AimVignette => {}
            }
        }
        // Borderless fullscreen by default unless windowed is chosen.
        Target::DisplayMode => dagger_gpu::ask_display_mode(value.is_none_or(|v| v >= 0.5)),
        Target::Hdr => dagger_gpu::hdr::ask_hdr(value.is_some_and(|v| v >= 0.5)),
        Target::CrowdDensity => crate::population::set_crowd(value.map(|v| v as f32)),
        Target::TrafficDensity => crate::population::set_traffic(value.map(|v| v as f32)),
        Target::Field { .. } | Target::OutputSize { .. } | Target::DrawScale => {}
    }
}

/// Toggles the `first_person` option live (F7 hotkey), persisting the choice
/// into `settings.ini` and applying it immediately.
pub fn toggle_first_person() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson) else {
        return;
    };
    let to = Some(usize::from(!crate::firstperson::on()));
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let def = opt.def;
    opt.wanted = to;
    opt.running = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    if let Err(e) = save(&s.path, &s.file.text()) {
        tracing::warn!("settings: could not save first_person to {} ({e})", s.path.display());
    }
    ours(def.target, to.map(|i| def.choices[i].value));
}

/// Writes the file's text, through a new file put in its place.
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("ini.new");
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path)
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs.
pub fn load(path: PathBuf) {
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save(&path, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    let file = file::File::parse(&text);
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: env(def),
        })
        .collect();
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    for e in file.entries() {
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            tracing::warn!(
                "settings: {} line {}: unknown key `{}`, ignored",
                path.display(),
                e.line,
                e.key
            );
            continue;
        };
        if o.def.at_launch() {
            // Not read from the file; `default` there asks for nothing.
            if !e.value.eq_ignore_ascii_case("default") {
                tracing::warn!(
                    "settings: {} line {}: {} is given at the launch ({}), not in this file; ignored",
                    path.display(),
                    e.line,
                    e.key,
                    o.def.env.unwrap_or_default()
                );
            }
            continue;
        }
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    for o in &mut opts {
        o.running = o.wanted;
        ours(o.def.target, o.written());
    }
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.iter().filter(|o| !o.def.at_launch()).count(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        let given = match &o.env {
            Some((_, v)) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            None => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    *state() = Some(State {
        path,
        file,
        opts,
        manager: None,
        live: false,
        applied: false,
    });
}

/// The output size this run asks for (the environment's); `None` where the
/// title keeps its own saved one. Known from [`load`] on.
pub fn output_size() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    let o = s.opts.iter().find(|o| matches!(o.def.target, Target::OutputSize { .. }))?;
    o.env.as_ref().map(|(_, v)| size_of(*v))
}

/// Whether this run keeps one of the title's screen effects (the variable's value, else the
/// file's at the start; kept at default and before the settings are loaded): for
/// `apps/dagger`'s patch before the title runs.
pub fn screen_effect_kept(effect: ScreenEffect) -> bool {
    let guard = state();
    let Some(s) = guard.as_ref() else { return true };
    s.opts
        .iter()
        .find(|o| o.def.target == Target::ScreenEffect(effect))
        .and_then(Opt::written)
        .is_none_or(|v| v >= 0.5)
}

/// The title's settings manager is hooked: its apply always, its update's
/// condition if `live` (else every change waits for the next start).
pub fn hooked(manager: &'static SettingsManager, live: bool) {
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        dagger_gpu::on_report(count::report);
    }
}

/// Diagnostics: what the hooks of the manager's update and of its condition
/// saw since the last report, so a run's log says whether a change made in
/// the menu was given, held by a flag of the manager ([`asking`] gives
/// nothing while either is set), and committed by an update.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use dagger_game::hooks::SettingsManager;

    /// The manager's offsets, read at every entry without the state's lock.
    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    /// Updates entered, and times the update's condition was asked.
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    /// Of them, with the pending flag set and with the restart flag set at
    /// entry, whether or not a change of ours waited.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    /// Of them, with a change of ours waiting, and of those held by a flag.
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// Sets of ours given, and of those the title took as no change.
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    /// At the update's entry.
    ///
    /// # Safety
    /// As [`super::updating`].
    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    /// The report's line: when the update ran or a change of ours waits.
    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

/// Reads a field of a settings block.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

/// Writes a field of a settings block.
///
/// # Safety
/// As [`read`], and the block writable.
unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

/// The value an option has in a settings block; `None` for one of the
/// layer's own options.
///
/// # Safety
/// As [`read`].
unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::Reflex
            | Target::FrameWarp
            | Target::Upscaler
            | Target::Sharpening
            | Target::Sharpener
            | Target::RayReconstruction
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::FirstPerson
            | Target::ScreenEffect(_)
            | Target::DisplayMode
            | Target::Hdr
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity => None,
        }
    }
}

/// Puts an option's value into a settings block; nothing for one of the
/// layer's own options.
///
/// # Safety
/// As [`write`].
unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
            }
            Target::UpscalerScale
            | Target::Reflex
            | Target::FrameWarp
            | Target::Upscaler
            | Target::Sharpening
            | Target::Sharpener
            | Target::RayReconstruction
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::FirstPerson
            | Target::ScreenEffect(_)
            | Target::DisplayMode
            | Target::Hdr
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity => {}
        }
    }
}

/// Card memory budget passed via `--card-budget` (in MB, 0 = unknown).
/// Used to tier automatic distant-detail defaults cleanly between <=8 GB and >=10 GB GPUs.
static CARD_BUDGET_MB: AtomicU64 = AtomicU64::new(0);

/// Records the card budget in MB (from `--card-budget`) before settings apply.
pub fn set_card_budget_mb(budget_mb: Option<u64>) {
    CARD_BUDGET_MB.store(budget_mb.unwrap_or(0), Ordering::Relaxed);
}

fn distant_detail_enabled() -> bool {
    !std::env::var("DAGGER_DISTANT_DETAIL")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn series_x_opt_enabled() -> bool {
    !std::env::var("DAGGER_SERIES_X_OPT")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn is_series_x_opt_controlled(key: &str) -> bool {
    matches!(
        key,
        "volumetrics_raymarch_resolution_unclamped"
            | "ssro_sample_count"
            | "deepsurface_quality"
            | "tree_tessellation_enabled"
            | "shadow_particle_shadows"
            | "rt_lod_light_shadows"
            | "map_msaa"
    )
}

fn is_distant_default_controlled(key: &str) -> bool {
    matches!(
        key,
        "imposter_quality"
            | "texture_streaming_quality"
            | "max_tex_upgrades_per_frame"
            | "world_height_shadow_quality"
            | "shadow_long_shadows"
            | "tree_quality"
            | "lod_scale"
            | "tex_lod_scale_global"
            | "tex_lod_scale_buildings"
            | "tex_lod_scale_objects"
            | "tex_lod_scale_hd"
            | "tex_lod_scale_lod"
            | "tex_lod_scale_slod1"
            | "hair_gpu_memory_budget"
            | "hair_simulation_quality"
            | "fur_display_quality"
    )
}

/// Upgrades cramped distant-detail defaults (imposters, distant texture
/// streaming/upgrades, heightmap shadows, distant trees, hair simulation, and
/// gentle geometry LOD distance on Series S) ONLY when the user left each
/// field at `default`. On Series X with <=8 GB cards (`series_x && !high_vram`),
/// preserves native Series X `lod_scale` / `tex_lod_scale_*` (which are already
/// full console distance) to avoid adding 1,000+ redundant distant draw calls.
/// Opt out with `DAGGER_DISTANT_DETAIL=0`.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn apply_distant_defaults(
    block: *mut u8,
    opts: &[Opt],
    draw_scale: Option<f64>,
    high_vram: bool,
    series_x: bool,
    first: bool,
    ours: &mut Vec<String>,
) {
    let scale = draw_scale.unwrap_or(1.0);
    for o in opts {
        if !is_distant_default_controlled(o.def.key) || o.written().is_some() {
            continue;
        }
        let Some(base) = o.title else {
            continue;
        };
        let target = match o.def.key {
            // Keep High (2) distant horizon imposters on both Series S and Series X
            // so distant trees, skylines, and city silhouettes stay crisp and never look blurry!
            "imposter_quality" => (base < 2.0).then_some(2.0),
            "texture_streaming_quality" => {
                // On 8 GB cards (`!high_vram`), keep the title's balanced residency ring
                // to avoid pushing dedicated VRAM past DXGI budget into PCIe spillover;
                // upgrade to High on >=10 GB cards.
                (high_vram && base < 2.0).then_some(2.0)
            }
            "world_height_shadow_quality" => {
                // High (2) distant heightmap shadows add crisp skyline depth & contrast
                // across distant buildings and hills with near-zero GPU/VRAM cost.
                (base < 2.0).then_some(2.0)
            }
            "shadow_long_shadows" => {
                // Enable long sun/building shadows on Series S (or >=10 GB Series X); on
                // Series X <=8 GB keep native off to avoid extra shadow-cascade draw calls.
                ((!series_x || high_vram) && base < 1.0).then_some(1.0)
            }
            "max_tex_upgrades_per_frame" => {
                // 24/frame on 8 GB cards (4.8x console default 5/frame) keeps distant
                // buildings, billboards, signs, and NPCs sharp & alive while driving.
                let want = if high_vram { 40.0 } else { 24.0 };
                (base < want).then_some(want)
            }
            "tree_quality" => {
                // Keep balanced foliage density/overdraw on 8 GB cards; High on >=10 GB.
                (high_vram && base < 2.0).then_some(2.0)
            }
            "lod_scale" if scale >= 1.0 && base > 0.0 => {
                // Keep distant cities, vehicles, and props alive & detailed:
                // +10% on Series X 8 GB, +18% on Series S 8 GB, +25% on >=10 GB.
                let mult = if high_vram {
                    1.25
                } else if series_x {
                    1.10
                } else {
                    1.18
                };
                let boosted = (base * scale * mult).clamp(0.15, 2.5_f64.max(base * scale));
                (boosted > base * scale + 0.001).then_some(boosted)
            }
            // RAGE `tex_lod_scale_*` is a DISTANCE-TO-MIP MULTIPLIER (smaller = SHARPER mip at
            // distance! Compare native defaults: mat_high=0.25, mat_med=0.5, mat_low=1.0, hd=1.0,
            // lod=2.0, slod1=4.0, slod2=8.0). NEVER multiply > 1.0 (which degrades textures into
            // blocky Minecraft mips!). Keep global/hd at native 1.0 on 8 GB cards to stay inside
            // VRAM budget while tightening distant buildings/objects/lod/slod1 for crisp skylines!
            "tex_lod_scale_buildings" if scale >= 1.0 && base > 0.0 => {
                let want = if high_vram { base * 0.65 } else { base * 0.75 };
                (want < base - 0.001).then_some(want.max(0.25))
            }
            "tex_lod_scale_objects" if scale >= 1.0 && base > 0.0 => {
                let want = if high_vram { base * 0.75 } else { base * 0.85 };
                (want < base - 0.001).then_some(want.max(0.25))
            }
            "tex_lod_scale_lod" if scale >= 1.0 && base > 0.0 => {
                let want = if high_vram { base * 0.50 } else { base * 0.625 };
                (want < base - 0.001).then_some(want.max(0.50))
            }
            "tex_lod_scale_slod1" if scale >= 1.0 && base > 0.0 => {
                let want = if high_vram { base * 0.50 } else { base * 0.625 };
                (want < base - 0.001).then_some(want.max(1.0))
            }
            "hair_gpu_memory_budget" => {
                // Keep full strand-hair density on characters & NPCs: High (2) on 8 GB, Ultra (3) on >=10 GB.
                let want = if high_vram { 3.0 } else { 2.0 };
                (base < want).then_some(want)
            }
            "hair_simulation_quality" | "fur_display_quality" => {
                // Ensure hair collision simulation (e.g. Lucia's hair against hoodie/collar)
                // and fur/beard/eyebrow rendering run at least at High (2).
                (base < 2.0).then_some(2.0)
            }
            _ => None,
        };
        if let Some(val) = target {
            // SAFETY: `o.def.target` is a valid `Target::Field` within `BLOCK_SIZE` bytes of `block`.
            unsafe { put(block, o.def.target, val) };
            if first {
                ours.push(format!("{} {} (auto distant; title {})", o.def.key, o.number(val), o.number(base)));
            }
        }
    }
}

/// Series X 8 GB optimization profile: trims the heaviest GPU/RT-VRAM hogs
/// (volumetric fog/lighting, RT BVH overhead, SSRO sample count, deep-surface
/// deformation, particle shadows, distant RT light shadows, map MSAA) while
/// keeping 100% of Series X's native lighting, RTGI, reflections, mirrors,
/// directional shadows, water, and full textures intact. Applies ONLY when
/// running Series X on a <=8 GB card and ONLY for fields the user left at
/// `default`. Opt out with `DAGGER_SERIES_X_OPT=0`.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn apply_series_x_8gb_profile(
    block: *mut u8,
    opts: &[Opt],
    first: bool,
    ours: &mut Vec<String>,
) {
    for o in opts {
        if !is_series_x_opt_controlled(o.def.key) || o.written().is_some() {
            continue;
        }
        let Some(base) = o.title else {
            continue;
        };
        let target = match o.def.key {
            // Keep native Series X `bvh_quality` (High), `tessellation` (High), and
            // `volumetrics_quality` (Ultra 4) 100% untouched so RT headlight shadows never
            // self-intersect coarse road BVH meshes and car high-beam volumetric cones stay
            // silky smooth without pixelation. Trim only zero-loss background passes here.
            "deepsurface_quality" => (base > 1.0).then_some(1.0),
            // 2 SSRO samples cleaned effortlessly by SVGF denoiser.
            "ssro_sample_count" => (base > 2.0).then_some(2.0),
            // Heavy micro-detail toggles with zero noticeable loss.
            "volumetrics_raymarch_resolution_unclamped"
            | "tree_tessellation_enabled"
            | "shadow_particle_shadows"
            | "rt_lod_light_shadows"
            | "map_msaa" => (base > 0.0).then_some(0.0),
            _ => None,
        };
        if let Some(val) = target {
            // SAFETY: `o.def.target` is a valid `Target::Field` within `BLOCK_SIZE` bytes of `block`.
            unsafe { put(block, o.def.target, val) };
            if first {
                ours.push(format!("{} {} (auto series-x 8gb; title {})", o.def.key, o.number(val), o.number(base)));
            }
        }
    }
}

fn is_draw_scale_controlled(key: &str) -> bool {
    matches!(key, "lod_scale" | "grass_lod" | "small_cull_threshold")
}

fn draw_scale_value(opts: &[Opt]) -> Option<f64> {
    opts.iter()
        .find(|o| o.def.target == Target::DrawScale)
        .and_then(Opt::written)
}

/// Scales un-overridden draw-distance fields (`lod_scale`, `grass_lod`,
/// and inverse `small_cull_threshold` for `< 1.0`) from their captured base `o.title`,
/// or restores `o.title` when `scale` is `None`.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn apply_draw_scale(block: *mut u8, opts: &[Opt], scale: Option<f64>) {
    for o in opts {
        if !is_draw_scale_controlled(o.def.key) || o.written().is_some() {
            continue;
        }
        let Some(base) = o.title else {
            continue;
        };
        let val = match scale {
            None => base,
            Some(s) => match o.def.key {
                "lod_scale" => {
                    if base > 0.0 {
                        (base * s).clamp(0.15, 4.0)
                    } else {
                        base
                    }
                }
                "grass_lod" => {
                    if base > 0.0 {
                        (base * s).clamp(0.10, 4.0)
                    } else {
                        base
                    }
                }
                "small_cull_threshold" => {
                    if s < 1.0 {
                        if base > 0.0 {
                            (base / s).min(4.0)
                        } else {
                            ((1.0 - s) * 2.5).clamp(0.0, 4.0)
                        }
                    } else {
                        base
                    }
                }
                _ => base,
            },
        };
        // SAFETY: `o.def.target` is a valid `Target::Field` within `BLOCK_SIZE` bytes of `block`.
        unsafe { put(block, o.def.target, val) };
    }
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: our
/// values into `block`, which the title is about to make current; the
/// title's own values read from it first where ours are not in it.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    let draw_scale = draw_scale_value(&s.opts);
    let mut ours = Vec::new();
    for o in &mut s.opts {
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        match o.written() {
            None => {
                if first
                    || o.title.is_none()
                    || !((draw_scale.is_some() && is_draw_scale_controlled(o.def.key))
                        || (distant_detail_enabled() && is_distant_default_controlled(o.def.key))
                        || (series_x_opt_enabled() && is_series_x_opt_controlled(o.def.key)))
                {
                    o.title = Some(was);
                }
            }
            Some(v) => {
                if first {
                    o.title = Some(was);
                }
                // SAFETY: as above, and writable (the caller).
                unsafe { put(block, o.def.target, v) };
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("DAGGER_FRAME_RATE") && o.env.is_some() && was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (DAGGER_FRAME_RATE)"
                    );
                }
            }
        }
    }
    if let Some(scale) = draw_scale {
        // SAFETY: `block` is writable (`BLOCK_SIZE` bytes) per caller contract.
        unsafe { apply_draw_scale(block, &s.opts, Some(scale)) };
        if first {
            ours.push(format!("draw_scale {}%", (scale * 100.0).round() as u32));
        }
    }
    let cap_mb = CARD_BUDGET_MB.load(Ordering::Relaxed);
    let high_vram = if cap_mb > 0 { cap_mb >= 10_000 } else { !dagger_gpu::cardmem::tight_budget() };
    let series_x = dagger_gpu::console::current() == dagger_gpu::console::Console::SeriesX;
    if distant_detail_enabled() {
        // SAFETY: `block` is writable (`BLOCK_SIZE` bytes) per caller contract.
        unsafe { apply_distant_defaults(block, &s.opts, draw_scale, high_vram, series_x, first, &mut ours) };
    }
    if series_x && !high_vram && series_x_opt_enabled() {
        // SAFETY: `block` is writable (`BLOCK_SIZE` bytes) per caller contract.
        unsafe { apply_series_x_8gb_profile(block, &s.opts, first, &mut ours) };
    }
    // SAFETY: the caller's block, writable.
    unsafe { ui_layout(block, first) };
    if first {
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
    }
}

/// The output this run's first settings apply made current.
struct RunOutput {
    /// The size the title makes its targets at, once (`(0, 0)` before it).
    size: (u32, u32),
    /// Whether that is the listed size put in place of one the title does
    /// not list ([`settle_output`]): kept so at every apply.
    fell_back: bool,
}

static RUN_OUTPUT: std::sync::Mutex<RunOutput> = std::sync::Mutex::new(RunOutput {
    size: (0, 0),
    fell_back: false,
});

/// The run's output size in `block` (its width and height at `at`): read at
/// the first apply into `run`. A size the title does not list (16:10: asked
/// for, or saved from a run that had `dagger-ultrawide`'s any-resolution
/// patches) without such patches in (`patched`, asked then: none asked
/// for, or they declined) would leave the title on one of its own modes
/// while the budget was sized for this one, so the listed size inside it
/// takes its place; the budget follows (`ON_OUTPUT`). That stays so at every
/// later apply, which would otherwise put the environment's size back
/// (`applying`) for the next frame reset to build its targets at.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn settle_output(
    block: *mut u8,
    (width_at, height_at): (usize, usize),
    first: bool,
    run: &mut RunOutput,
    patched: impl FnOnce() -> bool,
) {
    // SAFETY: inside the block (the table), by the caller.
    unsafe {
        if first {
            run.size = (
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            );
            let (w, h) = run.size;
            if w != 0 && h != 0 && !dagger_game::settings::title_lists(w, h) && !patched() {
                let (lw, lh) = listed_within(w, h);
                println!(
                    "ui layout      output {w}x{h} is not one of the title's sizes and no any-resolution patches are in (see the uw: lines): {lw}x{lh}"
                );
                run.size = (lw, lh);
                run.fell_back = true;
            }
        }
        if run.fell_back {
            write(block, width_at, Kind::U32, f64::from(run.size.0));
            write(block, height_at, Kind::U32, f64::from(run.size.1));
        }
    }
}

/// Called once with the run's output size at the first settings apply,
/// before the title makes its back buffers ([`on_output`]).
static ON_OUTPUT: std::sync::OnceLock<Box<dyn Fn(u32, u32) + Send + Sync>> = std::sync::OnceLock::new();

/// `f` is called once with the run's output size, at the title's first
/// settings apply: the size whichever way it was chosen (the environment,
/// or the title's own saved one), for what must be sized from it
/// before the title makes its back buffers (`apps/dagger` hooks'
/// `backbuffer_budget`).
pub fn on_output(f: impl Fn(u32, u32) + Send + Sync + 'static) {
    let _ = ON_OUTPUT.set(Box::new(f));
}

/// Whether `dagger-ultrawide`'s any-resolution patches are in the title this
/// run (`apps/dagger` mods, before the title starts, give the question;
/// [`ui_layout`] asks it once, at the first settings apply): only then does
/// the title take an output size it does not list.
static ANY_SIZE: std::sync::OnceLock<Box<dyn Fn() -> bool + Send + Sync>> =
    std::sync::OnceLock::new();

/// Gives [`ANY_SIZE`]'s question: `patched` answers whether the
/// any-resolution patches are in, and from then on that they stay as they
/// are (`dagger_ultrawide::settle`).
pub fn any_size_patches(patched: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = ANY_SIZE.set(Box::new(patched));
}

fn any_size() -> bool {
    ANY_SIZE.get().is_some_and(|patched| patched())
}

/// The largest of the title's own sizes inside `w` x `h` (the smallest of
/// them when none fits).
fn listed_within(w: u32, h: u32) -> (u32, u32) {
    dagger_game::settings::TITLE_SIZES
        .iter()
        .copied()
        .filter(|&(lw, lh)| lw <= w && lh <= h)
        .max_by_key(|&(lw, lh)| u64::from(lw) * u64::from(lh))
        .unwrap_or((1280, 720))
}

/// Retail b99f876b: the UI plane (the video settings' `uiOverlay` +0x638 and
/// `uiResolution` +0x63C, +0x640). With it on, the title makes a second set
/// of back buffers at that size, draws its interface into it and hands both
/// planes over (`dagger_gpu` planes stretches each over the window). With an
/// output other than 4K it is on at 4K, as the back-buffer budget sized for
/// that output expects (`apps/dagger` hooks' `backbuffer_budget`), also for a
/// size the title does not list (16:10): `dagger-ultrawide` reads this layer's
/// detour of the settings apply as a fork that forces 3840x2160 here, and
/// maps its UI from that size; at 4K it is
/// off, as the stock budget expects (a flag the title saved from a run at
/// another size would otherwise stay on). The size is the run's, from its
/// first apply: the title makes its back buffers once.
///
/// # Safety
/// `block` must be the title's settings block, writable.
unsafe fn ui_layout(block: *mut u8, first: bool) {
    let Some((width_at, height_at)) = SETTINGS.iter().find_map(|d| match d.target {
        Target::OutputSize { width_at, height_at } => Some((width_at, height_at)),
        _ => None,
    }) else {
        return;
    };
    let mut guard = RUN_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: inside the block (the table), by the caller.
    unsafe {
        settle_output(block, (width_at, height_at), first, &mut guard, any_size);
        let run = &guard.size;
        if first {
            println!(
                "ui layout      output {}x{}; the title's UI plane as it came: on {}, {}x{}",
                run.0,
                run.1,
                read(block, 0x638, Kind::Bool),
                read(block, 0x63C, Kind::U32),
                read(block, 0x640, Kind::U32)
            );
            if let Some(f) = ON_OUTPUT.get() {
                f(run.0, run.1);
            }
        }
        // When ultrawide / custom any-resolution patches are active (`any_size()`),
        // `apps/dagger` `hooks::backbuffer_budget` ALREADY allocates the separate UI
        // plane (e.g. 5160x2160 at 3440x1440). Keeping `0x638` ON for Series X
        // ultrawide puts subtitles, minimap, and HUD onto Plane 2 (`planes_over = 1`)
        // so FSR Frame Generation never jitters or echoes subtitles and minimap text!
        match *run {
            (0, _) | (_, 0) => {}
            (3840, 2160) if !any_size() => write(block, 0x638, Kind::Bool, 0.0),
            _ => {
                write(block, 0x638, Kind::Bool, 1.0);
                write(block, 0x63C, Kind::U32, 3840.0);
                write(block, 0x640, Kind::U32, 2160.0);
            }
        }
    }
}

/// At the entry of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted.
///
/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// At the entry of `frame_settings_mgr_needs_update(manager)`: a change
/// waiting to take effect in this run goes to the manager's set in a copy
/// of its current block, unless the manager holds a pending or a
/// restart-pending block of its own (then at a later frame).
///
/// The place is the title's: the manager's update is a node of a job
/// graph the title begins every frame, and this function is the node's
/// condition. With the settings file idle and nothing pending it answers
/// no and the update is not entered, which is every frame of the world;
/// the update itself is no place to hand a change over. The condition is
/// asked every frame, after the frame before's run of the graph was waited
/// for and before this one's update can be queued, so the set races with
/// no update, and its answer then has the pending flag the set raised:
/// the update commits the change in the same frame. A change of the
/// restart list needs no update (`dagger_game::settings::When::Reset`).
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    #[cfg(feature = "diagnostics")]
    count::asked();
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    // Aligned as the title's own blocks; a copy the title only reads.
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only
    // on this thread (by the apply).
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    let mut given = Vec::new();
    let mut live_frame_rate: Option<Option<u32>> = None;
    let mut recalc_draw_scale = false;
    for o in &mut s.opts {
        let Some(pick) = o.queued.take() else {
            continue;
        };
        o.running = pick;
        if o.def.target == Target::DrawScale {
            recalc_draw_scale = true;
            given.push(format!(
                "draw_scale={}",
                pick.map_or("default", |i| o.def.choices[i].text)
            ));
        } else if o.def.target.in_block()
            && let Some(v) = pick.map(|i| o.def.choices[i].value).or(o.title)
        {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(block, o.def.target, v) };
            given.push(format!("{}={}", o.def.key, o.number(v)));
            if o.def.key == "frame_rate" {
                live_frame_rate = Some(Some(v.round() as u32));
            }
            if is_draw_scale_controlled(o.def.key) && pick.is_none() {
                recalc_draw_scale = true;
            }
        } else if o.def.key == "frame_rate" {
            live_frame_rate = Some(None);
        }
    }
    if recalc_draw_scale {
        let scale = draw_scale_value(&s.opts);
        // SAFETY: our copy, BLOCK_SIZE bytes.
        unsafe { apply_draw_scale(block, &s.opts, scale) };
    }
    QUEUED.store(false, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        return;
    }
    if let Some(fps) = live_frame_rate {
        dagger_gpu::frame::apply_live_fps(fps);
    }
    // SAFETY: the manager's vtable and its set slot (the table); the set
    // reads the copy (frame_settings_copy into its pending block) and does
    // not keep it.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_default_is_a_display_label_only_for_the_upscaler() {
        for (key, expected) in [("upscaler", "Game Default (TAAU)"), ("reflex", "off")] {
            let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
            let i = def.choices.iter().position(|choice| choice.text == "off").unwrap();
            let opt = Opt { def, wanted: Some(i), running: Some(i), queued: None, title: None, env: None };
            assert_eq!(opt.text(Some(i)), expected);
            assert_eq!(opt.def.choices[i].text, "off");
        }
    }

    #[test]
    fn the_output_settles_once_and_a_fallback_holds_at_later_applies() {
        let (width_at, height_at) = SETTINGS
            .iter()
            .find_map(|d| match d.target {
                Target::OutputSize {
                    width_at,
                    height_at,
                } => Some((width_at, height_at)),
                _ => None,
            })
            .unwrap();
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = block.as_mut_ptr();
        let size = |b: *mut u8| unsafe {
            (
                read(b, width_at, Kind::U32) as u32,
                read(b, height_at, Kind::U32) as u32,
            )
        };
        let put = |b: *mut u8, (w, h): (u32, u32)| unsafe {
            write(b, width_at, Kind::U32, f64::from(w));
            write(b, height_at, Kind::U32, f64::from(h));
        };

        // 16:10 asked for, the patches declined: 2560x1440, and still at a
        // later apply that puts the environment's 2560x1600 back.
        let mut run = RunOutput {
            size: (0, 0),
            fell_back: false,
        };
        put(b, (2560, 1600));
        unsafe { settle_output(b, (width_at, height_at), true, &mut run, || false) };
        assert_eq!(
            (run.size, run.fell_back, size(b)),
            ((2560, 1440), true, (2560, 1440))
        );
        put(b, (2560, 1600));
        unsafe {
            settle_output(b, (width_at, height_at), false, &mut run, || {
                panic!("asked once")
            })
        };
        assert_eq!((run.size, size(b)), ((2560, 1440), (2560, 1440)));

        // The patches in: 16:10 stays.
        let mut run = RunOutput {
            size: (0, 0),
            fell_back: false,
        };
        put(b, (2560, 1600));
        unsafe { settle_output(b, (width_at, height_at), true, &mut run, || true) };
        assert_eq!(
            (run.size, run.fell_back, size(b)),
            ((2560, 1600), false, (2560, 1600))
        );

        // A listed size: the patches are not asked about.
        let mut run = RunOutput {
            size: (0, 0),
            fell_back: false,
        };
        put(b, (1920, 1080));
        unsafe {
            settle_output(b, (width_at, height_at), true, &mut run, || {
                panic!("not asked")
            })
        };
        assert_eq!(
            (run.size, run.fell_back, size(b)),
            ((1920, 1080), false, (1920, 1080))
        );
    }

    #[test]
    fn an_unlisted_size_without_the_patches_falls_back_to_the_listed_one_inside() {
        assert_eq!(listed_within(2560, 1600), (2560, 1440));
        assert_eq!(listed_within(3840, 2400), (3840, 2160));
        assert_eq!(listed_within(1920, 1200), (1920, 1080));
        assert_eq!(listed_within(1680, 1050), (1664, 936));
        assert_eq!(listed_within(1280, 800), (1280, 720));
        assert_eq!(listed_within(800, 600), (1280, 720));
    }

    #[test]
    fn first_person_hotkey_toggles_live_and_persists_to_settings_ini() {
        let def = SETTINGS.iter().find(|setting| setting.target == Target::FirstPerson).unwrap();
        let path = std::env::temp_dir().join(format!("dagger-fp-hotkey-{}.ini", std::process::id()));
        let contents = "[picture]\nfirst_person = off\n";
        let off = parse(def, "off").unwrap();
        let on = parse(def, "on").unwrap();
        *state() = Some(State {
            path: path.clone(),
            file: file::File::parse(contents),
            opts: vec![Opt { def, wanted: off, running: off, queued: None, title: None, env: None }],
            manager: None,
            live: false,
            applied: false,
        });
        ours(def.target, Some(0.0));
        assert!(!crate::firstperson::on());

        toggle_first_person();
        assert!(crate::firstperson::on());
        assert_eq!(state().as_ref().unwrap().opts[0].running, on);
        assert!(std::fs::read_to_string(&path).unwrap().contains("first_person = on"));

        toggle_first_person();
        assert!(!crate::firstperson::on());
        assert_eq!(state().as_ref().unwrap().opts[0].running, off);
        assert!(std::fs::read_to_string(&path).unwrap().contains("first_person = off"));

        *state() = None;
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn distant_defaults_upgrade_unridden_series_s_fields_without_overwriting_user_choice() {
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = block.as_mut_ptr();
        let make_opt = |key: &str, title: f64, wanted: Pick| {
            let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
            Opt { def, wanted, running: wanted, queued: None, title: Some(title), env: None }
        };
        let imposter_low = parse(SETTINGS.iter().find(|d| d.key == "imposter_quality").unwrap(), "low").unwrap();
        let opts = vec![
            make_opt("imposter_quality", 0.0, imposter_low),
            make_opt("texture_streaming_quality", 1.0, None),
            make_opt("max_tex_upgrades_per_frame", 5.0, None),
            make_opt("world_height_shadow_quality", 0.0, None),
            make_opt("tree_quality", 0.0, None),
            make_opt("lod_scale", 1.0, None),
        ];
        // Initialize explicit user override in block as 0.0 (low).
        unsafe { put(b, opts[0].def.target, 0.0) };
        let mut log = Vec::new();
        unsafe { apply_distant_defaults(b, &opts, Some(1.0), true, false, true, &mut log) };
        // User override (`imposter_quality = low`) stays untouched.
        assert_eq!(unsafe { get(b, opts[0].def.target) }, Some(0.0));
        // Un-overridden Series S defaults are upgraded cleanly for >=10 GB VRAM.
        assert_eq!(unsafe { get(b, opts[1].def.target) }, Some(2.0));
        assert_eq!(unsafe { get(b, opts[2].def.target) }, Some(40.0));
        assert_eq!(unsafe { get(b, opts[3].def.target) }, Some(2.0));
        assert_eq!(unsafe { get(b, opts[4].def.target) }, Some(2.0));
        assert_eq!(unsafe { get(b, opts[5].def.target) }, Some(1.25));
    }

    #[test]
    fn distant_defaults_stay_vram_safe_on_8gb_cards() {
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = block.as_mut_ptr();
        let make_opt = |key: &str, title: f64| {
            let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
            Opt { def, wanted: None, running: None, queued: None, title: Some(title), env: None }
        };
        let opts = vec![
            make_opt("imposter_quality", 0.0),
            make_opt("texture_streaming_quality", 0.0),
            make_opt("max_tex_upgrades_per_frame", 5.0),
            make_opt("world_height_shadow_quality", 0.0),
            make_opt("shadow_long_shadows", 0.0),
            make_opt("lod_scale", 1.0),
        ];
        unsafe { put(b, opts[5].def.target, 1.0) };
        let mut log = Vec::new();
        unsafe { apply_distant_defaults(b, &opts, Some(1.0), false, false, true, &mut log) };
        // 8 GB card (Series S): sharp horizon imposters, High height shadows, long shadows on,
        // 24/frame mip upgrade rate, and gentle +18% LOD boost while keeping the
        // streaming ring at Series S VRAM-safe defaults.
        assert_eq!(unsafe { get(b, opts[0].def.target) }, Some(2.0));
        assert_eq!(unsafe { get(b, opts[1].def.target) }, Some(0.0));
        assert_eq!(unsafe { get(b, opts[2].def.target) }, Some(24.0));
        assert_eq!(unsafe { get(b, opts[3].def.target) }, Some(2.0));
        assert_eq!(unsafe { get(b, opts[4].def.target) }, Some(1.0));
        assert!((unsafe { get(b, opts[5].def.target) }.unwrap() - 1.18).abs() < 1e-5);
    }

    #[test]
    fn series_x_8gb_profile_trims_heavy_passes_without_overwriting_user_choice() {
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = block.as_mut_ptr();
        let make_opt = |key: &str, title: f64, wanted: Pick| {
            let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
            Opt { def, wanted, running: wanted, queued: None, title: Some(title), env: None }
        };
        let deep_high = parse(SETTINGS.iter().find(|d| d.key == "deepsurface_quality").unwrap(), "high").unwrap();
        let opts = vec![
            make_opt("deepsurface_quality", 2.0, deep_high),
            make_opt("bvh_quality", 2.0, None),
            make_opt("volumetrics_quality", 4.0, None),
            make_opt("ssro_sample_count", 4.0, None),
            make_opt("shadow_particle_shadows", 1.0, None),
            make_opt("lod_scale", 1.0, None),
            make_opt("max_tex_upgrades_per_frame", 5.0, None),
        ];
        unsafe {
            put(b, opts[0].def.target, 2.0);
            put(b, opts[1].def.target, 2.0);
            put(b, opts[2].def.target, 4.0);
            put(b, opts[5].def.target, 1.0);
        }
        let mut log = Vec::new();
        unsafe {
            apply_distant_defaults(b, &opts, Some(1.0), false, true, true, &mut log);
            apply_series_x_8gb_profile(b, &opts, true, &mut log);
        }
        // User override (`deepsurface_quality = high`) stays untouched.
        assert_eq!(unsafe { get(b, opts[0].def.target) }, Some(2.0));
        // Native Series X BVH (High) and Volumetrics (Ultra 4) are preserved intact!
        assert_eq!(unsafe { get(b, opts[1].def.target) }, Some(2.0));
        assert_eq!(unsafe { get(b, opts[2].def.target) }, Some(4.0));
        // Background passes are still cleanly trimmed.
        assert_eq!(unsafe { get(b, opts[3].def.target) }, Some(2.0));
        assert_eq!(unsafe { get(b, opts[4].def.target) }, Some(0.0));
        // Series X 8 GB gets gentle +10% distant LOD boost + 24/frame texture upgrades.
        assert!((unsafe { get(b, opts[5].def.target) }.unwrap() - 1.10).abs() < 1e-5);
        assert_eq!(unsafe { get(b, opts[6].def.target) }, Some(24.0));
    }
}
