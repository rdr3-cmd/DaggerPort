//! Watches `OMSetRenderTargets` bindings to track the title's G-buffer pass at render
//! size (or any pass named by `DAGGER_RR_GBUFFER`), plus optional `DAGGER_RR_PROBE=<n>`
//! binding dump to inspect target formats on unknown scenes/builds.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Mutex, OnceLock};

use smallvec::SmallVec;

use super::Map;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    resource: usize,
    view_format: u32,
    format: u32,
    width: u64,
    height: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct Bound {
    pub frame: u64,
    pub slots: Vec<usize>,
    pub size: [u32; 2],
    pub draws: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Active {
    pub frame: u64,
    pub slots: SmallVec<[usize; 8]>,
    pub size: [u32; 2],
    pub draws: u64,
}

const MAX_CACHED_SIZES: usize = 8;
const MAX_CANDIDATES_PER_FRAME: usize = 4;

#[derive(Clone, Debug)]
struct Candidate {
    slots: Vec<usize>,
    draws: u64,
}

#[derive(Clone, Debug)]
struct SizeEntry {
    size: [u32; 2],
    frame: u64,
    candidates: SmallVec<[Candidate; MAX_CANDIDATES_PER_FRAME]>,
}

impl SizeEntry {
    fn best(&self) -> Option<Bound> {
        let best = self.candidates.iter().max_by_key(|c| c.draws)?;
        Some(Bound {
            frame: self.frame,
            slots: best.slots.clone(),
            size: self.size,
            draws: best.draws,
        })
    }
}

#[derive(Default)]
struct SizeCache {
    entries: Vec<SizeEntry>,
}

impl SizeCache {
    fn record(&mut self, bound: Bound) {
        if bound.draws == 0 {
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.size == bound.size) {
            if bound.frame > existing.frame {
                existing.frame = bound.frame;
                existing.candidates.clear();
                existing.candidates.push(Candidate { slots: bound.slots, draws: bound.draws });
            } else if bound.frame == existing.frame {
                if let Some(cand) = existing.candidates.iter_mut().find(|c| c.slots == bound.slots) {
                    cand.draws = cand.draws.saturating_add(bound.draws);
                } else if existing.candidates.len() < MAX_CANDIDATES_PER_FRAME {
                    existing.candidates.push(Candidate { slots: bound.slots, draws: bound.draws });
                } else if let Some(min_cand) = existing.candidates.iter_mut().min_by_key(|c| c.draws)
                    && bound.draws > min_cand.draws
                {
                    *min_cand = Candidate { slots: bound.slots, draws: bound.draws };
                }
            }
            return;
        }
        if self.entries.len() >= MAX_CACHED_SIZES
            && let Some((oldest, _)) = self.entries.iter().enumerate().min_by_key(|(_, e)| e.frame)
        {
            self.entries.swap_remove(oldest);
        }
        let mut candidates = SmallVec::new();
        candidates.push(Candidate { slots: bound.slots, draws: bound.draws });
        self.entries.push(SizeEntry { size: bound.size, frame: bound.frame, candidates });
    }

    fn latest_for(&self, render: [u32; 2]) -> Option<Bound> {
        self.entries.iter().find(|b| b.size == render).and_then(SizeEntry::best)
    }

    fn latest(&self) -> Option<Bound> {
        self.entries.iter().max_by_key(|b| b.frame).and_then(SizeEntry::best)
    }

    fn debug_summary_for(&self, render: [u32; 2]) -> String {
        let Some(entry) = self.entries.iter().find(|b| b.size == render) else {
            return "none".to_owned();
        };
        let mut s = format!("frame={} candidates={}:", entry.frame, entry.candidates.len());
        for (i, c) in entry.candidates.iter().enumerate() {
            let s0 = c.slots.first().copied().unwrap_or(0);
            let s1 = c.slots.get(1).copied().unwrap_or(0);
            let _ = write!(s, " [{i}: draws={} alb={s0:#x} nrm={s1:#x}]", c.draws);
        }
        s
    }
}

static LATEST: Mutex<SizeCache> = Mutex::new(SizeCache { entries: Vec::new() });

pub(crate) fn latest() -> Option<Bound> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).latest()
}

pub(crate) fn latest_for(render: [u32; 2]) -> Option<Bound> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).latest_for(render)
}

pub(crate) fn debug_summary_for(render: [u32; 2]) -> String {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).debug_summary_for(render)
}

pub(crate) fn commit(active: Active) {
    if active.draws == 0 {
        return;
    }
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).record(Bound {
        frame: active.frame,
        slots: active.slots.into_vec(),
        size: active.size,
        draws: active.draws,
    });
}

pub(crate) fn pass_key(formats: &[u32]) -> String {
    let formats: Vec<String> = formats.iter().map(|&f| if f == 0 { "_".to_owned() } else { f.to_string() }).collect();
    format!("pass:{}", formats.join("/"))
}

/// Whether a binding's pass key is wanted: by the first match's log line
/// (until `logged`) or by an active probe. A matched G-buffer pass is bound
/// each frame, and its key otherwise goes nowhere.
fn should_format_pass_key(logged: bool, probe_active: bool) -> bool {
    !logged || probe_active
}

pub(crate) fn active() -> bool {
    super::ready() || crate::svgf::enabled() || crate::wheel_stabilizer::enabled() || probe_frames().is_some()
}

fn probe_frames() -> Option<u64> {
    static FRAMES: OnceLock<Option<u64>> = OnceLock::new();
    *FRAMES.get_or_init(|| {
        let val = std::env::var("DAGGER_RR_PROBE").ok()?;
        match val.trim().parse::<u64>().ok()? {
            0 => None,
            1 => Some(120),
            n => Some(n.min(10_000)),
        }
    })
}

fn probe_dir() -> PathBuf {
    std::env::var_os("DAGGER_RR_PROBE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

#[derive(Default)]
struct Entry {
    count: u64,
    first_order: usize,
    last_frame: u64,
    depth_format: u32,
    depth_resource: usize,
    example: Vec<Slot>,
}

struct Probe {
    frames: u64,
    first_frame: Option<u64>,
    finished: bool,
    bindings: u64,
    entries: BTreeMap<String, Entry>,
}

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
const G_BUFFER_LIKE: (usize, u64, u32) = (3, 640, 360);

fn looks_like_gbuffer(slots: &[Slot]) -> bool {
    let live = slots.iter().filter(|s| s.resource != 0).collect::<Vec<_>>();
    live.len() >= G_BUFFER_LIKE.0
        && live.iter().all(|s| s.width >= G_BUFFER_LIKE.1 && s.height >= G_BUFFER_LIKE.2)
}

fn fits(slots: &[Slot], map: &Map, has_depth: bool) -> Option<[u32; 2]> {
    if !has_depth || slots.len() != map.pass.len() {
        return None;
    }
    if !slots.iter().zip(&map.pass).all(|(s, &f)| (s.resource == 0 && f == 0) || (s.resource != 0 && s.view_format == f)) {
        return None;
    }
    let mut size: Option<[u32; 2]> = None;
    for (_, slot) in map.slots() {
        let s = slots.get(slot)?;
        if s.resource == 0 {
            return None;
        }
        let target = [u32::try_from(s.width).ok()?, s.height];
        if *size.get_or_insert(target) != target {
            return None;
        }
    }
    size
}

fn record_probe(frame: u64, slots: &[Slot], depth_resource: usize, depth_format: u32, key: &str, frames: u64) {
    let report;
    {
        let mut guard = PROBE.lock().unwrap_or_else(|e| e.into_inner());
        let probe = guard.get_or_insert_with(|| Probe {
            frames,
            first_frame: None,
            finished: false,
            bindings: 0,
            entries: BTreeMap::new(),
        });
        if probe.finished {
            return;
        }
        if probe.first_frame.is_none() {
            if !looks_like_gbuffer(slots) {
                return;
            }
            probe.first_frame = Some(frame);
        }
        let first = probe.first_frame.unwrap_or(frame);
        if frame < first + probe.frames {
            probe.bindings += 1;
            let order = probe.entries.len() + 1;
            let entry = probe.entries.entry(key.to_owned()).or_insert_with(|| Entry {
                first_order: order,
                ..Default::default()
            });
            entry.count += 1;
            entry.last_frame = frame;
            entry.depth_format = depth_format;
            entry.depth_resource = depth_resource;
            entry.example = slots.to_vec();
            return;
        }
        probe.finished = true;
        let mut rows: Vec<_> = probe.entries.iter().collect();
        rows.sort_by_key(|(_, e)| (std::cmp::Reverse(e.count), e.first_order));
        let mut out = String::new();
        let _ = writeln!(out, "# Ray Reconstruction G-buffer probe: {} bindings across frames {first}..{}", probe.bindings, first + probe.frames);
        for (k, e) in rows {
            let _ = writeln!(out, "{}  (count={}, order={}, last_frame={}, depth={:#x} f{})", k, e.count, e.first_order, e.last_frame, e.depth_resource, e.depth_format);
            for (i, s) in e.example.iter().enumerate() {
                let _ = writeln!(out, "  slot {i}: res={:#x} view=f{} tex=f{} {}x{}", s.resource, s.view_format, s.format, s.width, s.height);
            }
        }
        report = Some((first, first + probe.frames - 1, out));
    }
    if let Some((start, end, body)) = report {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = probe_dir().join(format!("rr-gbuffer-{secs}.txt"));
        match std::fs::write(&path, body) {
            Ok(()) => tracing::info!(path = %path.display(), frames = format_args!("{start}..={end}"), "DAGGER_RR_PROBE: wrote G-buffer bindings"),
            Err(e) => tracing::warn!(path = %path.display(), "DAGGER_RR_PROBE: write failed: {e}"),
        }
    }
}

/// Inspects an `OMSetRenderTargets` binding with `(resource_address, rtv_view_format)` per slot.
/// Returns an `Active` tracker when the binding matches the G-buffer pass so the caller can count
/// real draw calls and commit the highest-draw-count pass per frame (preventing empty/secondary
/// indoor passes from overwriting the main G-buffer).
pub(crate) fn bound(slots: &[(usize, u32)], depth_resource: usize, depth_format: u32) -> Option<Active> {
    let map = if (super::ready() || crate::svgf::enabled() || crate::wheel_stabilizer::enabled()) && depth_resource != 0 {
        super::map().and_then(Result::ok).filter(|map| {
            slots.len() == map.pass.len() && slots.iter().zip(&map.pass).all(|(&(resource, format), &expected)| {
                if resource == 0 { expected == 0 } else { expected != 0 && (format == 0 || format == expected) }
            })
        })
    } else {
        None
    };
    let want_probe = probe_frames();
    if map.is_none() && want_probe.is_none() {
        return None;
    }
    // D3D12 binds 8 render targets at most: no allocation for a binding.
    let resolved: SmallVec<[Slot; 8]> = slots
        .iter()
        .map(|&(resource, view_format)| {
            let Some(held) = crate::resource::held_texture(resource) else {
                return Slot { resource: 0, view_format: 0, format: 0, width: 0, height: 0 };
            };
            let Some(host_tex) = crate::resource::host_copy_made(held.get()) else {
                return Slot { resource: 0, view_format: 0, format: 0, width: 0, height: 0 };
            };
            // SAFETY: live host texture while `held` keeps the title resource referenced.
            let desc = unsafe { host_tex.texture.GetDesc() };
            Slot {
                resource,
                view_format: if view_format != 0 { view_format } else { desc.Format.0 as u32 },
                format: desc.Format.0 as u32,
                width: desc.Width,
                height: desc.Height,
            }
        })
        .collect();
    let frame = crate::queue::presented() + 1;
    static LOGGED: AtomicBool = AtomicBool::new(false);
    let probing = want_probe.is_some() && crate::dlss::evaluated_count() > 0;
    let key = should_format_pass_key(LOGGED.load(Relaxed), probing).then(|| {
        let formats: SmallVec<[u32; 8]> = resolved.iter().map(|s| if s.resource == 0 { 0 } else { s.view_format }).collect();
        pass_key(&formats)
    });
    let mut active = None;
    if let Some(map) = map && let Some(size) = fits(&resolved, map, depth_resource != 0) {
        if !LOGGED.swap(true, Relaxed) {
            let key = key.as_deref().unwrap_or_default();
            let slot_desc: Vec<(usize, u32, u32)> = resolved
                .iter()
                .enumerate()
                .map(|(i, s)| (i, s.view_format, s.format))
                .collect();
            tracing::info!(pass = %key, ?size, slots = ?slot_desc, "Ray Reconstruction: G-buffer pass matched");
        }
        active = Some(Active {
            frame,
            slots: resolved.iter().map(|s| s.resource).collect(),
            size,
            draws: 0,
        });
    }
    if let Some(frames) = want_probe
        && probing
        && let Some(key) = &key
    {
        record_probe(frame, &resolved, depth_resource, depth_format, key, frames);
    }
    active
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliary_pass_does_not_overwrite_main_render_size() {
        let mut cache = SizeCache::default();
        cache.record(Bound { frame: 100, slots: vec![1, 2, 3], size: [2560, 1440], draws: 500 });
        cache.record(Bound { frame: 100, slots: vec![9, 8, 7], size: [1024, 1024], draws: 50 });
        let main = cache.latest_for([2560, 1440]).expect("main render size must stay cached");
        assert_eq!(main.slots, vec![1, 2, 3]);
        assert_eq!(main.frame, 100);
        assert_eq!(main.draws, 500);
    }

    #[test]
    fn latest_for_returns_none_when_only_other_size_exists() {
        let mut cache = SizeCache::default();
        cache.record(Bound { frame: 100, slots: vec![9, 8, 7], size: [1024, 1024], draws: 10 });
        assert!(cache.latest_for([2560, 1440]).is_none());
        assert_eq!(cache.latest().map(|b| b.size), Some([1024, 1024]));
    }

    #[test]
    fn same_size_new_frame_overwrites_old_frame_and_evicts_oldest_over_cap() {
        let mut cache = SizeCache::default();
        cache.record(Bound { frame: 10, slots: vec![1], size: [2560, 1440], draws: 100 });
        cache.record(Bound { frame: 11, slots: vec![2], size: [2560, 1440], draws: 80 });
        let updated = cache.latest_for([2560, 1440]).unwrap();
        assert_eq!(updated.frame, 11);
        assert_eq!(updated.slots, vec![2]);

        for i in 1..=MAX_CACHED_SIZES {
            cache.record(Bound { frame: 20 + i as u64, slots: vec![i], size: [640 + i as u32, 480], draws: 1 });
        }
        assert!(cache.latest_for([2560, 1440]).is_none(), "oldest size must be evicted when cap is exceeded");
    }

    #[test]
    fn secondary_low_draw_pass_does_not_overwrite_main_gbuffer_same_frame() {
        let mut cache = SizeCache::default();
        // Main G-buffer pass split across two command lists (400 + 350 = 750 draws).
        cache.record(Bound { frame: 42, slots: vec![10, 11], size: [1984, 832], draws: 400 });
        cache.record(Bound { frame: 42, slots: vec![10, 11], size: [1984, 832], draws: 350 });
        // Secondary indoor/empty pass later in the same frame with different targets and few/zero draws.
        cache.record(Bound { frame: 42, slots: vec![99, 98], size: [1984, 832], draws: 0 });
        cache.record(Bound { frame: 42, slots: vec![99, 98], size: [1984, 832], draws: 12 });
        let main = cache.latest_for([1984, 832]).unwrap();
        assert_eq!(main.slots, vec![10, 11]);
        assert_eq!(main.draws, 750);
    }

    #[test]
    fn zero_draw_binding_is_ignored() {
        let mut cache = SizeCache::default();
        cache.record(Bound { frame: 50, slots: vec![1, 2], size: [1984, 832], draws: 200 });
        cache.record(Bound { frame: 51, slots: vec![9, 8], size: [1984, 832], draws: 0 });
        let best = cache.latest_for([1984, 832]).unwrap();
        assert_eq!(best.frame, 50);
        assert_eq!(best.slots, vec![1, 2]);
    }

    #[test]
    fn pass_key_is_formatted_only_for_the_first_match_log_or_a_probe() {
        assert!(should_format_pass_key(false, false), "the first match logs its key");
        assert!(should_format_pass_key(false, true));
        assert!(should_format_pass_key(true, true), "a probe records every key");
        assert!(!should_format_pass_key(true, false), "logged and no probe: no key to format");
    }
}
