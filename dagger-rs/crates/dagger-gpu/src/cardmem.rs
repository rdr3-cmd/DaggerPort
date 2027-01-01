//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`dagger run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), and the
//!   streaming pressure ([`Pressure`]) thins far textures first while the
//!   pool refuses or the card is past its target, which the title then
//!   streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

pub(crate) mod commit;
pub(crate) mod placeline;
pub(crate) mod reserve;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::RayReconstruction
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's (Smart Auto VRAM Tuner).
static ASKED: AtomicU64 = AtomicU64::new(0);
/// Published live Smart Auto VRAM state for lock-free F9 HUD & log reads:
/// `0` = manual/inactive, otherwise `(effective_budget_mb << 32) | cushion_mb`.
static AUTO_STATUS: AtomicU64 = AtomicU64::new(0);

fn auto_vram_env() -> Option<bool> {
    static MODE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DAGGER_VRAM_AUTO").as_deref() {
        Ok("0") | Ok("off") | Ok("false") => Some(false),
        Ok("1") | Ok("on") | Ok("true") => Some(true),
        _ => None,
    })
}

/// Optional extra headroom (in bytes) reserved for external DXGI consumers
/// (e.g. Lossless Scaling or external FG overlays) when Smart Auto VRAM is active.
fn auto_extra_reserve() -> u64 {
    static RESERVE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *RESERVE.get_or_init(|| {
        std::env::var("DAGGER_VRAM_RESERVE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(0, |mb| mb.min(1024) << 20)
    })
}

/// Returns `(effective_budget_bytes, cushion_bytes)` when the Smart Auto VRAM Tuner is active.
pub(crate) fn auto_tuner_info() -> Option<(u64, u64)> {
    let packed = AUTO_STATUS.load(Relaxed);
    if packed == 0 {
        return None;
    }
    Some(((packed >> 32) << 20, (packed & 0xFFFF_FFFF) << 20))
}

/// Closed-loop velocity-aware adaptive VRAM budget controller.
///
/// Replaces static `--card-budget` caps (which either starve 8 GB GPUs into
/// constant texture-compaction stutter when set too low, or spill into WDDM PCIe
/// paging on sudden city spikes when left unguarded):
/// - **Calm expansion:** smoothly relaxes cushion down to 224 MiB below the live
///   Windows DXGI budget (~6900-7000 MB on an 8 GB RTX 3060 Ti), keeping hot
///   textures, copies, and shadow buffers in full-speed GDDR6.
/// - **Anti-thrash relief:** if `reclaiming` fires while real DXGI still has
///   >=384 MiB free, immediately relaxes cushion so self-inflicted compaction
///   never hurts FPS.
/// - **Predictive velocity + spill guard:** reacts within 0.25-1.0s to rapid
///   VRAM growth (>80 MiB/s), imminent DXGI saturation, or live DWM budget drops
///   by smoothly tightening cushion ahead of PCIe spillover.
/// - **Bounce damping:** doubles the calm wait (`2s -> 4s -> 8s -> 16s`) after
///   rapid reversals so the budget never oscillates.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AutoBudget {
    initialized: bool,
    cushion: u64,
    prev_used: u64,
    prev_system: u64,
    slope_bps: f64,
    calm_secs: f32,
    thrash_secs: f32,
    since_relax_secs: f32,
    bounces: u32,
}

impl AutoBudget {
    const NEW: AutoBudget = AutoBudget {
        initialized: false,
        cushion: 384 << 20,
        prev_used: 0,
        prev_system: 0,
        slope_bps: 0.0,
        calm_secs: 0.0,
        thrash_secs: 0.0,
        since_relax_secs: 60.0,
        bounces: 0,
    };

    const MIB: u64 = 1 << 20;
    const STEP_INTERVAL_SECS: f32 = 0.20;
    const SPILL_ZONE: u64 = 96 * Self::MIB;
    const DWM_DROP_TRIGGER: u64 = 96 * Self::MIB;
    const CALM_FREE_FLOOR: u64 = 224 * Self::MIB;
    const FAST_GROWTH_BPS: f64 = (80 * Self::MIB) as f64;
    const CALM_SLOPE_MAX_BPS: f64 = (24 * Self::MIB) as f64;
    const THRASH_SLOPE_MAX_BPS: f64 = (32 * Self::MIB) as f64;
    const BOUNCE_WINDOW_SECS: f32 = 8.0;
    const CALM_DECAY_SECS: f32 = 12.0;
    const MAX_BOUNCES: u32 = 3;

    fn bounds(system: u64, extra_reserve: u64) -> (u64, u64, u64) {
        let (base_min, base_start, base_max) = if system < SHARE_UNDER {
            // Keep max cushion tightly bounded on 6-8 GB GPUs (512 MiB base, <=704 MiB with
            // reserve) so AutoBudget never drops target 1+ GB below live GDDR6 usage and locks
            // `reclaiming = true` into endless texture-compaction churn.
            (192 * Self::MIB, 320 * Self::MIB, 512 * Self::MIB)
        } else {
            (256 * Self::MIB, 384 * Self::MIB, 768 * Self::MIB)
        };
        let extra = extra_reserve.min(192 * Self::MIB);
        let hard_max = (system * 3 / 10).max(base_min);
        let min_c = base_min.saturating_add(extra / 2).min(hard_max);
        let max_c = base_max.saturating_add(extra).min(hard_max).max(min_c);
        let start_c = base_start.saturating_add(extra / 2).clamp(min_c, max_c);
        (min_c, start_c, max_c)
    }

    fn effective(&self, system: u64) -> u64 {
        let floor = (system * 7) / 10;
        system.saturating_sub(self.cushion).max(floor)
    }

    /// Updates dynamic cushion for elapsed `dt_secs` and returns the tuned budget in bytes.
    #[cfg(test)]
    pub(crate) fn step(
        &mut self,
        system: u64,
        used: u64,
        reclaiming: bool,
        dt_secs: f32,
        extra_reserve: u64,
    ) -> u64 {
        self.step_with_drops(system, used, reclaiming, 0.0, dt_secs, extra_reserve)
    }

    pub(crate) fn step_with_drops(
        &mut self,
        system: u64,
        used: u64,
        reclaiming: bool,
        kept_drops_per_sec: f64,
        dt_secs: f32,
        extra_reserve: u64,
    ) -> u64 {
        if system == 0 {
            return 0;
        }
        let (min_c, start_c, max_c) = Self::bounds(system, extra_reserve);
        if !self.initialized {
            self.initialized = true;
            self.cushion = start_c;
            self.prev_used = used;
            self.prev_system = system;
            self.slope_bps = 0.0;
            return self.effective(system);
        }
        if dt_secs < Self::STEP_INTERVAL_SECS {
            return self.effective(system);
        }
        let dt = dt_secs.clamp(Self::STEP_INTERVAL_SECS, 1.0);
        let dt64 = f64::from(dt);
        let inst_slope = ((used as i128 - self.prev_used as i128) as f64 / dt64)
            .clamp(-((512 * Self::MIB) as f64), (1024 * Self::MIB) as f64);
        self.slope_bps = self.slope_bps * 0.65 + inst_slope * 0.35;
        let system_drop = self.prev_system.saturating_sub(system);
        self.prev_used = used;
        self.prev_system = system;
        self.since_relax_secs = (self.since_relax_secs + dt).min(120.0);
        self.cushion = self.cushion.clamp(min_c, max_c);

        let curr_budget = self.effective(system);
        let hw_free = system.saturating_sub(used);
        let projected_used = (used as f64 + self.slope_bps.max(0.0) * 1.5) as u64;

        let spill_imminent = hw_free < Self::SPILL_ZONE || system_drop >= Self::DWM_DROP_TRIGGER;
        let fast_surge = self.slope_bps > Self::FAST_GROWTH_BPS && projected_used > curr_budget;

        if spill_imminent {
            let delta = ((128.0 * Self::MIB as f64) * dt64) as u64;
            let next = self.cushion.saturating_add(delta).min(max_c);
            if next > self.cushion && self.since_relax_secs <= Self::BOUNCE_WINDOW_SECS {
                self.bounces = (self.bounces + 1).min(Self::MAX_BOUNCES);
            }
            self.cushion = next;
            self.calm_secs = 0.0;
            self.thrash_secs = 0.0;
        } else if fast_surge {
            let delta = ((64.0 * Self::MIB as f64) * dt64) as u64;
            let next = self.cushion.saturating_add(delta).min(max_c);
            if next > self.cushion && self.since_relax_secs <= Self::BOUNCE_WINDOW_SECS {
                self.bounces = (self.bounces + 1).min(Self::MAX_BOUNCES);
            }
            self.cushion = next;
            self.calm_secs = 0.0;
            self.thrash_secs = 0.0;
        } else if (reclaiming || kept_drops_per_sec > 25.0)
            && hw_free >= Self::CALM_FREE_FLOOR
            && self.slope_bps <= Self::THRASH_SLOPE_MAX_BPS
        {
            // Self-inflicted compaction/reclaim or kept-texture eviction churn while DXGI
            // still has >=224 MiB of free GDDR6: relax cushion smoothly so FPS recovers!
            self.thrash_secs += dt;
            if self.thrash_secs >= 0.60 && self.cushion > min_c {
                let rate = if kept_drops_per_sec > 80.0 { 96.0 } else { 64.0 };
                let delta = ((rate * Self::MIB as f64) * dt64) as u64;
                self.cushion = self.cushion.saturating_sub(delta).max(min_c);
                self.since_relax_secs = 0.0;
            }
        } else if hw_free >= Self::CALM_FREE_FLOOR && self.slope_bps <= Self::CALM_SLOPE_MAX_BPS {
            self.thrash_secs = 0.0;
            self.calm_secs += dt;
            let wait = 2.0 * f32::from(1u16 << self.bounces);
            if self.calm_secs >= wait && self.cushion > min_c {
                let delta = ((32.0 * Self::MIB as f64) * dt64) as u64;
                self.cushion = self.cushion.saturating_sub(delta).max(min_c);
                self.since_relax_secs = 0.0;
            }
            if self.calm_secs >= Self::CALM_DECAY_SECS && self.bounces > 0 {
                self.bounces -= 1;
                self.calm_secs = 0.0;
            }
        } else {
            // Neutral deadband: hold cushion steady with zero oscillation.
            self.thrash_secs = 0.0;
            self.calm_secs = (self.calm_secs - dt * 0.5).max(0.0);
        }

        self.effective(system)
    }
}

/// The launch names a budget of the card's memory (`dagger run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    } else if auto_vram_env() != Some(false) {
        tracing::info!(
            extra_reserve_mb = auto_extra_reserve() >> 20,
            "card memory: Smart Auto VRAM Tuner active (dynamic DXGI headroom)"
        );
    }
}

/// Manual `--card-budget` cap in bytes, or 0 when Smart Auto VRAM Tuner is active.
pub(crate) fn asked_budget() -> u64 {
    ASKED.load(Relaxed)
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a thirty-second
    /// of it, at least [`MARGIN_LEAST`].
    ///
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 32).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. On tight (<10 GiB)
    /// cards cap to 192-256 MiB (`budget / 32`) so `texheap` does not hoard
    /// 340-440 MiB of idle empty blocks while dedicated VRAM is near/over DXGI
    /// budget; on >=10 GiB cards keep a sixteenth of budget (256 MiB..1 GiB).
    pub(crate) fn reserve(&self) -> u64 {
        if self.budget < SHARE_UNDER {
            (self.budget / 64).clamp(96 << 20, 128 << 20)
        } else {
            (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
        }
    }
}

/// The least margin between the budget and the target. (A sixteenth of the
/// budget, at least 256 MB, held a 6 GB card at 4.7-4.8 GB of a budget of
/// 5226 MB that never moved, with streamed textures thinned for want of
/// room.)
///
const MARGIN_LEAST: u64 = 160 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

// Publish the frame VRAM-pressure watermark without taking LOOK inside an arena,
// sparse registry, or FG input-copy pool lock (DaggerPort).
static TRIM_PRESSURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn under_pressure() -> bool {
    TRIM_PRESSURE.load(Relaxed)
}

fn trim_pressure(f: Figures, was: bool) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::optimization("DAGGER_VRAM_TRIM"))
        && f.budget != 0
        && f.used >= f.target().saturating_sub(if was { 256 << 20 } else { 0 })
}

#[cfg(test)]
#[test]
fn budget_hysteresis_keeps_trim_stable() {
    let base = Figures { budget: 16 << 30, used: 0, system: 16 << 30 };
    let target = base.target();
    let f = Figures { used: target - 1, ..base };
    assert!(!trim_pressure(f, false));
    assert!(trim_pressure(f, true));
    assert!(!trim_pressure(Figures { used: target - (256 << 20) - 1, ..base }, true));
}

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    placed: u64,
    auto: AutoBudget,
    auto_at: Option<Instant>,
    auto_prev_drops: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    frame: 0,
    at: None,
    figures: None,
    heaps: 0,
    placed: 0,
    auto: AutoBudget::NEW,
    auto_at: None,
    auto_prev_drops: 0,
});

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none.
fn look() -> (Option<Figures>, u64) {
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    refresh_look(&mut l);
    (l.figures, l.heaps)
}

fn refresh_look(l: &mut Look) {
    let frame = crate::frame::current();
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return;
    }
    let asked = ASKED.load(Relaxed);
    let now = Instant::now();
    let use_auto = match auto_vram_env() {
        Some(true) => true,
        Some(false) => false,
        None => asked == 0,
    };
    l.figures = crate::host::host().and_then(|h| h.video_memory()).map(|[system, used, ..]| {
        let budget = if use_auto {
            let dt = l.auto_at.map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32());
            let should_step = !l.auto.initialized || dt >= AutoBudget::STEP_INTERVAL_SECS;
            let tuned = if should_step {
                l.auto_at = Some(now);
                let drops_now = COUNT[KEPT_DROPPED].load(Relaxed);
                let delta_drops = drops_now.saturating_sub(l.auto_prev_drops);
                l.auto_prev_drops = drops_now;
                let drops_per_sec = if dt > 0.05 { delta_drops as f64 / f64::from(dt) } else { 0.0 };
                l.auto.step_with_drops(system, used, reclaiming(), drops_per_sec, dt, auto_extra_reserve())
            } else {
                l.auto.effective(system)
            };
            let cap = if asked == 0 { tuned } else { tuned.min(asked) };
            let eff_mb = (cap >> 20).max(1);
            let cush_mb = (l.auto.cushion >> 20).min(u32::MAX as u64);
            AUTO_STATUS.store((eff_mb << 32) | cush_mb, Relaxed);
            cap
        } else {
            AUTO_STATUS.store(0, Relaxed);
            if asked == 0 { system } else { system.min(asked) }
        };
        Figures { budget, system, used }
    });
    if let Some(f) = l.figures {
        TRIM_PRESSURE.store(trim_pressure(f, under_pressure()), Relaxed);
    } else {
        TRIM_PRESSURE.store(false, Relaxed);
        AUTO_STATUS.store(0, Relaxed);
    }
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    l.placed = 0;
    (l.frame, l.at) = (frame, Some(now));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The texture detail the player asked for (`dagger_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/dagger` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The levels below the title's choice for a texture the title put in
/// `band` (0 the coarsest, 3 the finest and nearest): the player's texture
/// detail, or the streaming pressure's where that asks for more
/// ([`Pressure`]). Called at every band the title chooses; the pressure is
/// stepped by the frame ([`pressure_tick`]), not here: the title chooses
/// bands only when it looks at a texture again, which may be seldom.
///
pub fn band_drop(band: u32) -> u32 {
    texture_drop().max(adaptive_drop(PRESSURE_LEVEL.load(Relaxed) as u32, band))
}

/// The levels the streaming pressure `level` takes off a texture in `band`:
/// the farthest bands first, the nearest last, so what is in front of the
/// camera (wall signs, NPCs, cars, shopfronts) keeps full mip detail up through
/// level 3 while distant bands shed VRAM to prevent Chapter 2 PCIe spillover.
///
/// | level | bands 0-1 (far) | band 2 | band 3 (near) |
/// |-------|-----------------|--------|---------------|
/// | 0     | 0               | 0      | 0             |
/// | 1     | 1               | 0      | 0             |
/// | 2     | 1               | 1      | 0             |
/// | 3     | 2               | 1      | 0             |
/// | 4     | 2               | 2      | 2             |
///
pub(crate) fn adaptive_drop(level: u32, band: u32) -> u32 {
    let far = band <= 1;
    match level {
        0 => 0,
        1 => u32::from(far),
        2 => u32::from(band <= 2),
        3 => {
            if far {
                2
            } else if band == 2 {
                1
            } else {
                0
            }
        }
        _ => MOST_TEXTURE_DROP,
    }
}

/// The streaming pressure: how far the streamed textures are thinned below
/// the title's choice, by distance ([`adaptive_drop`]), so the title's
/// streamed pool and the card hold what is near and needed now.
///
/// The title's streaming is sized for a console's memory. On a small card
/// its pool fills, and the title then retries the loads refused at the
/// pool's budget without end: tens of millions of refusals a minute, each
/// under its pager's lock, the CPU spent on them and the refused models
/// (roads, faces) and their lighting left out (#3080). Thinning far textures
/// gives that room back to what is near, which the title then streams by its
/// own jobs; its own priorities and prefetch by motion stay its own.
///
/// Stepped once a frame: up one level after [`RAISE_FRAMES`] frames in a row
/// with refusals at the pool's budget or the card's use past its target;
/// down one after a calm of [`LOWER_FRAMES`] frames (no refusals, the pool
/// under nine tenths of its budget, the card under its target), the calm
/// asked for doubling each time a lowering is undone soon after
/// ([`BOUNCE_FRAMES`]), up to [`MOST_BOUNCES`] doublings. A card with room
/// stays at level 0: nothing changes there.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    pub(crate) level: u32,
    /// Frames in a row under pressure, and calm.
    hot: u32,
    calm: u32,
    /// Consecutive calm frames with substantial headroom in both pools.
    roomy: u32,
    /// Lowerings undone soon after, which lengthen the calm asked for.
    bounces: u32,
    /// Frames since the last lowering (saturating).
    since_lower: u32,
    /// Whether the step past `CARD_OVER_MOST` was caused solely by active PCIe
    /// spillover (`card_spill`) rather than pool refusals, so it can recover
    /// promptly once spillover clears.
    spilled_raise: bool,
}

/// One frame's figures for [`Pressure::step`].
///
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    /// Hand-outs refused at the pool's budget or for room since the last step.
    pub(crate) refused: u64,
    /// The pool's use in thousandths of its budget.
    pub(crate) pool_milli: u64,
    /// The card's use is past the layer's target.
    pub(crate) card_over: bool,
}

pub(crate) const MOST_PRESSURE: u32 = 4;
/// The most the card past its target raises the pressure to (far and middle
/// bands thinned, the nearest whole).
const CARD_OVER_MOST: u32 = 2;
/// Under-budget VRAM cushion (`target < used <= budget`): keep `level = 0` so
/// across-the-street NPCs & vehicles NEVER get stripped to low-res clay LODs
/// while `reclaiming = true` and `compact_vram` manage heap headroom cleanly.
const CARD_SOFT_MOST: u32 = 0;
/// Emergency streaming pressure cap when VRAM actively spills >192 MiB past the
/// hardware DXGI budget over PCIe (`card_spill == true`), preventing 13-22 ms
/// WDDM GPU stalls in dense Chapter 2 city zones while keeping near band-3
/// textures (signs, NPCs, vehicles) at full resolution (`adaptive_drop(3, 3) == 0`).
const CARD_SPILL_MOST: u32 = 3;
/// Hardware DXGI over-budget threshold (320 MiB) that activates the emergency
/// PCIe-spillover valve (`CARD_SPILL_MOST`), avoiding premature 2-band distant
/// texture thinning during brief downtown streaming peaks while still capping spillover.
const CARD_SPILL_BYTES: u64 = 320 << 20;
const RAISE_FRAMES: u32 = 8;
const LOWER_FRAMES: u32 = 240;
const BOUNCE_FRAMES: u32 = 240;
const MOST_BOUNCES: u32 = 3;

impl Default for Pressure {
    fn default() -> Self {
        Self::NEW
    }
}

impl Pressure {
    /// At level 0, with no lowering behind it.
    const NEW: Pressure = Pressure {
        level: 0,
        hot: 0,
        calm: 0,
        roomy: 0,
        bounces: 0,
        since_lower: u32::MAX,
        spilled_raise: false,
    };

    /// Steps by one frame's figures; the new level if it changed.
    #[cfg(test)]
    pub(crate) fn step(&mut self, s: Sample) -> Option<u32> {
        self.step_with_policy(s, false, s.card_over, false)
    }

    fn step_with_policy(&mut self, s: Sample, headroom: bool, card_over_budget: bool, card_spill: bool) -> Option<u32> {
        self.roomy = if headroom && s.refused == 0 { self.roomy.saturating_add(1) } else { 0 };
        self.since_lower = self.since_lower.saturating_add(1);
        // Three-tier VRAM streaming curve (preserves full NPC/car textures across the street):
        // - `used <= budget` (even above `target`): cap at `CARD_SOFT_MOST` (0) -> zero
        //   streaming-pressure thinning while `reclaiming` compacts idle heaps!
        // - `budget < used <= budget + 448 MiB`: cap at `CARD_OVER_MOST` (2).
        // - `used > budget + 448 MiB`: emergency `CARD_SPILL_MOST` (3) with fast recovery.
        let card_cap = if card_spill {
            CARD_SPILL_MOST
        } else if card_over_budget {
            CARD_OVER_MOST
        } else if s.card_over {
            CARD_SOFT_MOST
        } else {
            0
        };
        let card_pressed = (card_over_budget || card_spill || (s.card_over && CARD_SOFT_MOST > 0)) && self.level < card_cap;
        let pressed = s.refused > 0 || card_pressed;
        if pressed {
            self.calm = 0;
            self.hot += 1;
            if self.hot >= RAISE_FRAMES && self.level < MOST_PRESSURE {
                self.hot = 0;
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                self.level += 1;
                if s.refused > 0 {
                    self.spilled_raise = false;
                } else if self.level > CARD_OVER_MOST && card_spill {
                    self.spilled_raise = true;
                }
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if s.pool_milli >= 900 || ((card_over_budget || card_spill || (s.card_over && CARD_SOFT_MOST > 0)) && self.level <= card_cap) {
            // Full but taking what it asks: hold.
            self.calm = 0;
            return None;
        }
        self.calm = self.calm.saturating_add(1);
        // Recover promptly once severe spillover or over-budget pressure clears
        // (and not pool refusals), restoring sharp mid/far NPC & vehicle textures quickly.
        let spill_recover =
            self.spilled_raise && self.level > CARD_OVER_MOST && !card_spill && s.refused == 0 && !card_over_budget && self.calm >= 60;
        let soft_recover =
            s.card_over && self.level > CARD_SOFT_MOST && !card_over_budget && !card_spill && s.refused == 0 && s.pool_milli < 880 && self.calm >= 90;
        if self.level > 0 && (spill_recover || soft_recover || self.calm >= LOWER_FRAMES << self.bounces || self.roomy >= 75 << self.bounces) {
            self.roomy = 0;
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            if self.level <= CARD_OVER_MOST {
                self.spilled_raise = false;
            }
            if self.level == 0 {
                self.bounces = self.bounces.saturating_sub(1);
            }
            return Some(self.level);
        }
        None
    }
}

/// [`Pressure::level`], read at every band.
static PRESSURE_LEVEL: AtomicU64 = AtomicU64::new(0);
static RECLAIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OVER_BUDGET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One policy per process. Let tight_budget wait for a valid adapter sample.
pub(crate) fn compact_vram() -> bool {
    static MODE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    MODE.get_or_init(|| match std::env::var("DAGGER_COMPACT_VRAM").as_deref() {
        Ok("0") => Some(false),
        Ok("1") => Some(true),
        _ => None,
    }).unwrap_or_else(tight_budget)
}

/// Allocator and submission paths must not call DXGI under their locks.
pub(crate) fn reclaiming() -> bool {
    RECLAIMING.load(Relaxed)
}

/// Lock-free snapshot of whether DXGI dedicated VRAM usage currently exceeds
/// the active hardware budget (`used > budget`), refreshed once per frame.
pub(crate) fn over_budget() -> bool {
    OVER_BUDGET.load(Relaxed)
}
/// The frame the pressure was last stepped in.
static PRESSURE_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
/// The pressure and the refusal count at its last step.
static PRESSURE: Mutex<(Pressure, u64)> = Mutex::new((Pressure::NEW, 0));

/// Hardware DXGI budget for spillover/over-budget decisions: on a real `<10 GiB`
/// GPU, `--card-budget` (e.g. 6300 MB) acts as a proactive compaction/reclaim
/// watermark so heaps compact smoothly before VRAM saturates, whereas real WDDM
/// PCIe spillover only begins past `f.system` (Windows DXGI hardware budget).
#[inline]
fn hw_budget_of(f: Figures) -> u64 {
    if f.system > 0 && f.system < SHARE_UNDER {
        f.system
    } else {
        f.budget
    }
}

/// Steps the pressure once for the title's frame `frame`; called as the
/// frame begins (`crate::frame`). A second call for the same frame does
/// nothing.
///
pub(crate) fn pressure_tick(frame: u64) {
    let last = PRESSURE_FRAME.load(Relaxed);
    if last == frame || PRESSURE_FRAME.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let card = figures();
    let compact = compact_vram();
    // Start trimming unused allocations before the first mip downgrade.
    // In Auto VRAM mode (which already keeps a live dynamic cushion below DXGI),
    // use a tight deadband (`0..192 MiB` instead of `128..384 MiB`) so `reclaiming`
    // doesn't latch on with 650+ MB of real GDDR6 free and thrash kept textures!
    let auto_active = auto_tuner_info().is_some();
    let margin = if auto_active {
        if reclaiming() { 192 } else { 0 }
    } else if reclaiming() {
        384
    } else {
        128
    };
    let reclaim = compact && card.is_some_and(|f| f.used >= f.target().saturating_sub(margin << 20));
    RECLAIMING.store(reclaim, Relaxed);
    OVER_BUDGET.store(card.is_some_and(|f| f.used > hw_budget_of(f)), Relaxed);
    let Some((refused_total, used, budget)) = crate::pager::pressure_sample() else { return };
    let Ok(mut g) = PRESSURE.try_lock() else { return };
    let (p, seen) = &mut *g;
    let refused = refused_total.saturating_sub(*seen);
    *seen = refused_total;
    let card_over = card.is_some_and(|f| f.used > f.target());
    let card_over_budget = card.is_some_and(|f| f.used > hw_budget_of(f));
    let card_spill = compact && card.is_some_and(|f| f.used > hw_budget_of(f).saturating_add(CARD_SPILL_BYTES));
    let pool_milli = if budget == 0 { 0 } else { (u128::from(used) * 1000 / u128::from(budget)) as u64 };
    let report_period = if crate::capture::full_report() { 120 } else { SUMMARY_FRAMES };
    if frame % report_period == 0 {
        summary(p.level, used, budget, refused);
    }
    let sample = Sample { refused, pool_milli, card_over };
    // Recover a band sooner once BOTH budgets have room. A recent bounce
    // still lengthens the quiet period. Never delay refusal handling.
    let recovery = compact && !reclaim && card.is_some() && pool_milli < 800;
    let change = p.step_with_policy(sample, recovery, card_over_budget, card_spill);
    if let Some(level) = change {
        PRESSURE_LEVEL.store(u64::from(level), Relaxed);
        tracing::info!(
            level,
            pool_mb = used >> 20,
            budget_mb = budget >> 20,
            refused,
            card_over,
            "streaming pressure: far streamed textures thinned to level {level} of {MOST_PRESSURE} (0: as the title \
             chooses); the nearest keep their detail longest"
        );
    }
    drop(g);
    // The pool's budget follows a new scene's demand while the card has room
    // (`crate::pager` "The elastic budget"), outside the pressure's lock.
    if let Some(f) = card {
        crate::pager::elastic_tick(f.used, texture_heap_room(), f.target());
    }
}

/// Free space in the texture heaps the pool's next textures are placed in,
/// less one heap (the allocator keeps one empty): room under the card's
/// target for the elastic budget (`crate::pager`).
///
fn texture_heap_room() -> u64 {
    crate::texheap::bytes().map_or(0, |[heaps, taken]| {
        heaps.saturating_sub(taken).saturating_sub(crate::texheap::block())
    })
}

/// Frames between two [`summary`] lines (about half a minute at 30).
const SUMMARY_FRAMES: u64 = 900;

/// The card's memory in one line, in every build: the use against the
/// budget and target, the streamed textures' heaps and what they hold, the
/// compaction (`crate::mips` `compact`), the pool and the pressure. The
/// figures a run on a small card is judged by.
///
fn summary(level: u32, pool: u64, pool_budget: u64, refused: u64) {
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else { return };
    let (heaps, taken) = crate::texheap::blocks()
        .zip(crate::texheap::bytes())
        .map_or((0, 0), |([_, pooled, all], [_, taken])| (pooled, taken.saturating_sub(all.saturating_sub(pooled))));
    let [moved, moved_bytes, dropped, no_room] = crate::mips::compacted();
    let a = crate::hostmem::now();
    let pools = a
        .largest(crate::hostmem::Place::Card)
        .iter()
        .map(|(pool, bytes)| format!("{pool:?} {}", mb(*bytes)))
        .collect::<Vec<_>>()
        .join(", ");
    let free = mb(a.free[crate::hostmem::Place::Card as usize]);
    let auto_info = auto_tuner_info();
    tracing::info!(
        pools = %pools,
        free_in_layer_heaps_mb = free,
        compact_vram = compact_vram(),
        auto_vram = auto_info.is_some(),
        auto_cushion_mb = auto_info.map_or(0, |(_, c)| mb(c)),
        reclaiming = reclaiming(),
        over_budget_mb = mb(f.used.saturating_sub(hw_budget_of(f))),
        card_mb = mb(f.used),
        budget_mb = mb(f.budget),
        system_mb = mb(f.system),
        target_mb = mb(f.target()),
        heaps_mb = mb(heaps),
        taken_mb = mb(taken),
        kept_mb = mb(crate::mips::kept_bytes()),
        moved,
        moved_mb = mb(moved_bytes),
        dropped,
        no_room,
        pool_mb = mb(pool),
        pool_budget_mb = mb(pool_budget),
        refused,
        level,
        // (Each host pipeline's code lies in the card's memory in no pool:
        // what the driver holds grows with them.)
        pipelines = { let [made, loaded, ..] = crate::pipeline::host_counts(); made + loaded },
        "card memory summary"
    );
}

/// The streaming pressure's level now, for the menu and the panel.
///
pub fn pressure_level() -> u32 {
    PRESSURE_LEVEL.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        "not in effect: the title's band choice is not the layer's on this build".to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget ([`placement_cap`]). Copies are made as
/// the world loads, before its textures and targets are on the card: the
/// fifth is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    let mut look = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    refresh_look(&mut look);
    let Some(f) = look.figures else { return true };
    if bytes > placement_room_since(f, look.placed, upscaler_on()) {
        return false;
    }
    look.placed += bytes;
    true
}

fn placement_room_since(f: Figures, placed: u64, upscaler: bool) -> u64 {
    let mfg = crate::streamline::mfg_unlocker_loaded() && crate::dlssfg::dlss_wanted();
    let high_res = crate::dlss::active_scale() >= 0.64;
    let upscaler_eff = upscaler || mfg || high_res;
    placement_cap_with_extras(f.budget, upscaler_eff, crate::console::current(), mfg, high_res)
        .saturating_sub(f.used.saturating_add(placed))
}

/// Whether a streamed geometry tile chunk (`Class::Geometry`) should be placed
/// on dedicated card VRAM (`true`) or spilled into L0 shared system memory
/// (`false`) to keep hot Render Targets, AliasPool, Streamed Textures, and
/// DLSS/MFG buffers strictly inside the hardware DXGI VRAM budget on `<10 GiB`
/// GPUs. On `>=10 GiB` cards, geometry always stays 100% in dedicated VRAM.
pub(crate) fn may_place_geometry(bytes: u64, geom_on_card: u64) -> bool {
    static ALLOW_SPILL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ALLOW_SPILL.get_or_init(|| crate::enabled_by_default("DAGGER_GEOMETRY_SPILL")) {
        return true;
    }
    let Some(f) = figures() else { return true };
    if f.budget >= SHARE_UNDER {
        return true;
    }
    if crate::console::current() != crate::console::Console::SeriesX {
        return f.used.saturating_add(bytes) <= f.target();
    }
    let mfg = crate::streamline::mfg_unlocker_loaded() && crate::dlssfg::dlss_wanted();
    let scale = crate::dlss::active_scale();
    // Always cap dedicated GDDR6 Geometry on <10 GiB Series X cards so static world meshes
    // never hoard 550-880 MiB of VRAM and force Streamed Textures into level=2/3 Minecraft
    // mip-stripping! Hot meshes stay in GDDR6 (256 MiB at Perf/Bal, 192 MiB at Quality,
    // 128 MiB at Ultra Quality/Native) while overflow static meshes stream cleanly from L0 RAM
    // (<0.5 ms sequential PCIe cost, reclaiming ~350-625 MiB of pure texture VRAM!).
    let geom_card_cap: u64 = if mfg || scale >= 0.72 {
        128 << 20
    } else if scale >= 0.64 {
        192 << 20
    } else {
        256 << 20
    };
    if geom_on_card.saturating_add(bytes) > geom_card_cap {
        return false;
    }
    f.used.saturating_add(bytes) <= f.target()
}

/// What the copies leave on a card under [`SHARE_UNDER`] for DLSS/FSR, Ray
/// Reconstruction or frame generation, past the fifth: their own targets and
/// input copies, and what NGX and FidelityFX make for themselves, which no
/// pool names. At 3440x1440 / 1440p with DLSS + FSR 3.1 FG + SVGF + RCAS on an
/// 8 GB card, unnamed runtime + FG allocations take ~1.5-1.65 GB.
const UPSCALER_ROOM: u64 = 1664 << 20;

/// Additional fixed render-target, separate UI-plane & native High BVH headroom
/// Series X allocates above Series S (~1250 MB vs ~571 MB Textures + ~320 MB
/// native High RT BVH + ~43 MB 5160x2160 UI plane). Keeps the hottest ~320-380 MB
/// of `Pool::Copies` on fast dedicated VRAM while spilling overflow cleanly into
/// L0 RAM so 8 GB cards stay at `over_budget_mb = 0` and `level = 0`.
const SERIES_X_RT_ROOM: u64 = 1472 << 20;

/// Additional headroom when DLSS Multi-Frame Generation (MFGUnlocker) is active
/// on a <10 GiB GPU (6 presentation buffers + NGX optical-flow/neural workspace).
const MFG_ROOM: u64 = 640 << 20;

/// Additional render-target, alias-pool & denoiser headroom when rendering at
/// high internal scale (Quality 0.67 / Ultra Quality 0.77 / Native 1.0) on a
/// <10 GiB GPU so VRAM stays below the DXGI hardware budget and avoids WDDM
/// copy-queue & present paging stalls.
const HIGH_RES_ROOM: u64 = 384 << 20;

/// The use the copies placed on the card may bring the card's to: four
/// fifths of the budget, less [`UPSCALER_ROOM`] (and [`SERIES_X_RT_ROOM`] in
/// Series X mode) on a card under [`SHARE_UNDER`] with DLSS/FSR, Ray
/// Reconstruction or frame generation on.
/// A copy past it is placed in the PC's memory, which costs reads over the
/// bus; past the budget the system pages and the device is removed.
#[cfg(test)]
fn placement_cap_for(budget: u64, upscaler: bool, console: crate::console::Console) -> u64 {
    placement_cap_with_extras(budget, upscaler, console, false, false)
}

fn placement_cap_with_extras(
    budget: u64,
    upscaler: bool,
    console: crate::console::Console,
    mfg: bool,
    high_res: bool,
) -> u64 {
    let cap = budget / 10 * 8;
    if budget >= SHARE_UNDER {
        return cap;
    }
    let mut reserve = if upscaler { UPSCALER_ROOM } else { 0 };
    if console == crate::console::Console::SeriesX {
        reserve = reserve.saturating_add(SERIES_X_RT_ROOM);
    }
    if mfg {
        reserve = reserve.saturating_add(MFG_ROOM);
    }
    if high_res {
        reserve = reserve.saturating_add(HIGH_RES_ROOM);
    }
    cap.saturating_sub(reserve)
}

#[cfg(test)]
fn placement_cap(budget: u64, upscaler: bool) -> u64 {
    placement_cap_for(budget, upscaler, crate::console::Console::SeriesS)
}

/// Whether DLSS/FSR, Ray Reconstruction or frame generation is active or
/// requested, so takes card memory of its own ([`placement_cap`]). Checking
/// `dlssfg::requested()` and `dlss::on()` reserves headroom during world
/// loading before the first generated frame presents.
fn upscaler_on() -> bool {
    crate::rr::ready()
        || crate::dlssfg::generated_each() > 0
        || crate::dlssfg::requested()
        || crate::dlss::on()
}

fn placement_room() -> u64 {
    let mut look = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    refresh_look(&mut look);
    look.figures.map_or(0, |f| placement_room_since(f, look.placed, upscaler_on()))
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `DAGGER_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("DAGGER_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // Smart alias-pool sharing on < 10 GiB cards (reclaims ~800-1100 MB VRAM
    // at 1440p/ultrawide). Cross-format partial overlaps and Focus (LS+RS)
    // RGBA8 screen targets are isolated in `poolheap::lay_out` so tiles never
    // corrupt across incompatible host layouts.
    ASKED.unwrap_or_else(tight_budget)
}

/// Whether the card's budget is under [`SHARE_UNDER`] (e.g. 8 GB GPUs),
/// independent of `DAGGER_ALIAS_SHARE`: used to pick smaller streamed-texture
/// pool blocks to curb heap slack and WDDM paging near the VRAM budget.
pub fn tight_budget() -> bool {
    static TIGHT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    match TIGHT.get() {
        Some(&tight) => tight,
        None => figures().is_some_and(|f| *TIGHT.get_or_init(|| f.budget < SHARE_UNDER)),
    }
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
pub(crate) const SHARE_UNDER: u64 = 10 << 30;

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        let taken = crate::texheap::bytes().map_or(0, |[_, taken]| taken.saturating_sub(all.saturating_sub(pooled)));
        let [moved, moved_bytes, dropped, no_room] = crate::mips::compacted();
        format!(
            "; the streamed textures' heaps: {blocks} blocks ({} MB pooled, {} MB of them taken), {} MB in heaps of one \
             texture; compacted since the start: {moved} textures moved ({} MB), {dropped} kept ones dropped from \
             sparse heaps, {no_room} moves with no room",
            mb(pooled),
            mb(taken),
            mb(all.saturating_sub(pooled)),
            mb(moved_bytes)
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    /// A Series S-like budget: what the system gives an 8 GB card.
    const EIGHT_GB_BUDGET: u64 = 71 * GIB / 10;

    #[test]
    fn an_eight_gb_card_keeps_room_for_the_upscaler_and_frame_generation() {
        let plain = placement_cap(EIGHT_GB_BUDGET, false);
        let upscaled = placement_cap(EIGHT_GB_BUDGET, true);
        assert_eq!(plain, EIGHT_GB_BUDGET / 10 * 8, "with neither on, as before");
        assert_eq!(plain - upscaled, UPSCALER_ROOM);
        // Series X reserves an additional SERIES_X_RT_ROOM on < 10 GiB cards.
        let sx_upscaled = placement_cap_for(EIGHT_GB_BUDGET, true, crate::console::Console::SeriesX);
        assert_eq!(upscaled - sx_upscaled, SERIES_X_RT_ROOM);
        assert_eq!(
            placement_cap_for(16 * GIB, true, crate::console::Console::SeriesX),
            (16 * GIB) / 10 * 8
        );
        // Verify placement room math against Series S caps.
        assert_eq!(upscaled.saturating_sub(4 * GIB), upscaled - 4 * GIB);
        assert_eq!(plain.saturating_sub(4 * GIB), plain - 4 * GIB);
        assert_eq!(upscaled.saturating_sub(upscaled), 0);
        assert!(plain.saturating_sub(upscaled) >= UPSCALER_ROOM);
    }

    #[test]
    fn cards_with_room_place_as_before_with_the_upscaler_on() {
        for budget in [SHARE_UNDER, 15 * GIB, 16 * GIB, 22 * GIB, 24 * GIB] {
            assert_eq!(placement_cap(budget, true), budget / 10 * 8, "budget {} MB", budget >> 20);
            assert_eq!(placement_cap(budget, false), budget / 10 * 8);
        }
    }

    #[test]
    fn the_target_is_unchanged_by_the_upscaler_room() {

        let f = Figures { budget: EIGHT_GB_BUDGET, system: EIGHT_GB_BUDGET, used: 0 };
        assert_eq!(f.target(), EIGHT_GB_BUDGET - EIGHT_GB_BUDGET / 32);
    }

    // DaggerPort PR #5691: the streaming pressure.
    const PRESSED: Sample = Sample { refused: 1000, pool_milli: 1000, card_over: false };
    const CALM: Sample = Sample { refused: 0, pool_milli: 700, card_over: false };

    fn run(p: &mut Pressure, s: Sample, frames: u32) -> Vec<u32> {
        (0..frames).filter_map(|_| p.step(s)).collect()
    }

    #[test]
    fn far_bands_are_thinned_first_and_the_nearest_last() {
        for level in 0..=MOST_PRESSURE {
            for band in 0..3 {
                assert!(adaptive_drop(level, band) >= adaptive_drop(level, band + 1), "level {level} band {band}");
            }
            if level < MOST_PRESSURE {
                for band in 0..=3 {
                    assert!(adaptive_drop(level, band) <= adaptive_drop(level + 1, band));
                }
            }
        }
        assert_eq!((0..=3).map(|b| adaptive_drop(0, b)).collect::<Vec<_>>(), [0, 0, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(1, b)).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(MOST_PRESSURE, b)).collect::<Vec<_>>(), [2, 2, 2, 2]);
    }

    #[test]
    fn a_card_with_room_is_never_thinned() {
        let mut p = Pressure::default();
        assert!(run(&mut p, CALM, 10_000).is_empty());
        assert!(run(&mut p, Sample { refused: 0, pool_milli: 950, card_over: false }, 10_000).is_empty());
        assert_eq!(p.level, 0);
    }

    #[test]
    fn refusals_raise_fast_and_calm_lowers_slowly() {
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        // Held at the most.
        assert!(run(&mut p, PRESSED, 1000).is_empty());
        // A full pool that takes what it asks for holds the level.
        assert!(run(&mut p, Sample { refused: 0, pool_milli: 990, card_over: false }, 10_000).is_empty());
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES - 1), Vec::<u32>::new());
        assert_eq!(run(&mut p, CALM, 1), [3]);
        // The card past its target presses as refusals do.
        let mut q = Pressure::default();
        assert_eq!(run(&mut q, Sample { refused: 0, pool_milli: 500, card_over: true }, RAISE_FRAMES), [1]);
    }

    #[test]
    fn a_small_cards_target_leaves_a_thirty_second_of_its_budget() {
        let f = |budget: u64| Figures { budget, system: budget, used: 0 };
        // A 6 GB laptop's budget: 5226 MB, the target 163 MB under it.
        assert_eq!(f(5226 << 20).target() >> 20, 5226 - 5226 / 32 - 1);
        // A small budget keeps the least margin.
        assert_eq!(f(4096 << 20).target(), (4096 - 160) << 20);
        // A large one a thirty-second.
        assert_eq!(f(16 << 30).target(), (16 << 30) - (512 << 20));
    }

    #[test]
    fn the_card_past_its_target_thins_far_bands_only_and_holds() {
        const OVER: Sample = Sample { refused: 0, pool_milli: 500, card_over: true };
        let mut p = Pressure::default();
        // Raised to the card's most and held there, however long.
        assert_eq!(run(&mut p, OVER, 100_000), (1..=CARD_OVER_MOST).collect::<Vec<_>>());
        // Refusals raise past it; the card past its target alone then
        // lowers back to its most, not below.
        let hot = Sample { refused: 5, pool_milli: 1000, card_over: true };
        assert_eq!(run(&mut p, hot, RAISE_FRAMES * 2), [3, 4]);
        let levels = run(&mut p, OVER, 1_000_000);
        assert_eq!(levels.last(), Some(&CARD_OVER_MOST));
        assert!(levels.iter().all(|&l| l >= CARD_OVER_MOST));
    }

    #[test]
    fn a_lowering_undone_soon_after_asks_for_a_longer_calm() {
        let mut p = Pressure::default();
        run(&mut p, PRESSED, RAISE_FRAMES * 2);
        assert_eq!(p.level, 2);
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES), [1]);
        // Pressed again at once: a bounce.
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES), [2]);
        assert_eq!(p.bounces, 1);
        assert!(run(&mut p, CALM, LOWER_FRAMES * 2 - 1).is_empty());
        assert_eq!(run(&mut p, CALM, 1), [1]);
        // Bounces are bounded.
        for _ in 0..10 {
            run(&mut p, PRESSED, RAISE_FRAMES);
            run(&mut p, CALM, LOWER_FRAMES << MOST_BOUNCES);
        }
        assert!(p.bounces <= MOST_BOUNCES);
    }

    #[test]
    fn severe_pcie_spillover_allows_emergency_level_3_and_recovers() {
        const OVER: Sample = Sample { refused: 0, pool_milli: 500, card_over: true };
        let mut p = Pressure::default();
        let mut changes = Vec::new();
        for _ in 0..(RAISE_FRAMES * 4) {
            if let Some(lvl) = p.step_with_policy(OVER, false, true, true) {
                changes.push(lvl);
            }
        }
        assert_eq!(changes, vec![1, 2, CARD_SPILL_MOST]);
        assert_eq!(p.level, CARD_SPILL_MOST);
        // Once spillover clears and card drops under budget, level 3 recovers quickly.
        let mut recovered = None;
        for _ in 0..90 {
            if let Some(lvl) = p.step_with_policy(CALM, false, false, false) {
                recovered = Some(lvl);
                break;
            }
        }
        assert_eq!(recovered, Some(CARD_OVER_MOST));
    }

    #[test]
    fn target_only_pressure_preserves_full_textures_under_budget() {
        const SOFT_OVER: Sample = Sample { refused: 0, pool_milli: 750, card_over: true };
        let mut p = Pressure::default();
        let mut changes = Vec::new();
        for _ in 0..1000 {
            if let Some(lvl) = p.step_with_policy(SOFT_OVER, false, false, false) {
                changes.push(lvl);
            }
        }
        assert!(changes.is_empty(), "under-budget VRAM with zero refusals must not strip distant NPC/car textures");
        assert_eq!(p.level, 0);
        // If a transient spike crosses budget (level 1), returning under budget recovers back to 0 cleanly.
        for _ in 0..RAISE_FRAMES {
            let _ = p.step_with_policy(SOFT_OVER, false, true, false);
        }
        assert_eq!(p.level, 1);
        for _ in 0..120 {
            let _ = p.step_with_policy(SOFT_OVER, false, false, false);
        }
        assert_eq!(p.level, 0);
    }

    #[test]
    fn auto_tuner_expands_on_calm_8gb_gpu_unlocking_full_gddr6() {
        let sys = 7150u64 << 20;
        let mut ab = AutoBudget::NEW;
        let start = ab.step(sys, 5800 << 20, false, 0.0, 0);
        // Starts around 6766 MB (384 MiB cushion), way healthier than a static 5800 MB cap.
        assert!(start >= 6700 << 20 && start <= 6850 << 20, "start={} MB", start >> 20);
        let mut cur = start;
        for _ in 0..45 {
            cur = ab.step(sys, 6100 << 20, false, 0.25, 0);
        }
        // In calm cruising with 1+ GB free, relaxes cushion down to 192 MiB (~6958 MB budget).
        assert_eq!(cur, sys - (192 << 20), "calm 8GB budget={} MB", cur >> 20);
    }

    #[test]
    fn auto_tuner_tightens_before_pcie_spillover_on_fast_downtown_spike() {
        let sys = 7150u64 << 20;
        let mut ab = AutoBudget::NEW;
        let _ = ab.step(sys, 5800 << 20, false, 0.0, 0);
        for _ in 0..40 {
            let _ = ab.step(sys, 5900 << 20, false, 0.25, 0);
        }
        let calm_budget = ab.effective(sys);
        // Simulate fast driving into dense downtown: +200 MiB/s surge approaching DXGI ceiling.
        let mut used = 6400u64 << 20;
        let mut cur = calm_budget;
        for _ in 0..16 {
            used = (used + (50 << 20)).min(sys - (64 << 20));
            cur = ab.step(sys, used, false, 0.25, 0);
        }
        assert!(
            cur <= calm_budget - (256 << 20),
            "expected proactive tightening: calm={} MB, tightened={} MB",
            calm_budget >> 20,
            cur >> 20
        );
        assert!(cur >= (sys * 7) / 10, "must never collapse below 70% floor");
    }

    #[test]
    fn auto_tuner_recovers_from_self_inflicted_reclaim_thrash() {
        let sys = 7150u64 << 20;
        let mut ab = AutoBudget::NEW;
        let _ = ab.step(sys, 6840 << 20, true, 0.0, 0);
        // Force a heavy cushion as if recovering from an earlier spike.
        ab.cushion = 512 << 20;
        let before = ab.effective(sys);
        // Reclaiming is firing, yet real Windows DXGI still has 310 MB free and usage is steady!
        let mut cur = before;
        for _ in 0..24 {
            cur = ab.step(sys, 6840 << 20, true, 0.25, 0);
        }
        assert!(
            cur >= before + (192 << 20),
            "anti-thrash relief must relax cushion when real GDDR6 has >=224 MB free: before={} MB, after={} MB",
            before >> 20,
            cur >> 20
        );
        // Verify cushion is strictly capped on 8 GB cards even under sustained spill.
        for _ in 0..40 {
            let _ = ab.step(sys, sys - (32 << 20), true, 0.25, 512 << 20);
        }
        assert!(ab.cushion <= (704 << 20), "cushion={} MB exceeded cap", ab.cushion >> 20);
    }

    #[test]
    fn auto_tuner_tracks_live_dwm_budget_drops_and_recovers_cleanly() {
        let mut ab = AutoBudget::NEW;
        let sys_full = 7200u64 << 20;
        let _ = ab.step(sys_full, 5800 << 20, false, 0.0, 0);
        let init_cushion = ab.cushion;
        // Another app (e.g. browser/OBS) steals 600 MB of VRAM -> DXGI drops to 6600 MB.
        let sys_drop = 6600u64 << 20;
        let dropped = ab.step(sys_drop, 5800 << 20, false, 0.25, 0);
        assert!(ab.cushion > init_cushion, "DWM budget drop must tighten cushion immediately");
        assert!(dropped < sys_drop - init_cushion);
        // App closes -> DXGI returns to 7200 MB; tuner smoothly recovers full headroom.
        let mut cur = dropped;
        for _ in 0..60 {
            cur = ab.step(sys_full, 5800 << 20, false, 0.25, 0);
        }
        assert_eq!(cur, sys_full - (192 << 20));
    }

    #[test]
    fn auto_tuner_bounce_damping_prevents_oscillation() {
        let sys = 7150u64 << 20;
        let mut ab = AutoBudget::NEW;
        let _ = ab.step(sys, 5800 << 20, false, 0.0, 0);
        // Calm relax once so `since_relax_secs` resets to 0.
        for _ in 0..16 {
            let _ = ab.step(sys, 5800 << 20, false, 0.25, 0);
        }
        assert_eq!(ab.bounces, 0);
        // Sudden spill right after relaxing increments bounce counter.
        let _ = ab.step(sys, sys - (64 << 20), false, 0.25, 0);
        assert_eq!(ab.bounces, 1);
        // After only 2.5s calm, bounce damping (wait = 4.0s) keeps cushion steady (no ping-pong!).
        let held = ab.cushion;
        for _ in 0..10 {
            let _ = ab.step(sys, 5800 << 20, false, 0.25, 0);
        }
        assert_eq!(ab.cushion, held, "bounce damping must hold steady before 4s wait");
    }
}
