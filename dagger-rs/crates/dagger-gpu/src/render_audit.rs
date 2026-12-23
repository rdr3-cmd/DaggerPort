//! Lightweight, zero-frame-cost render coverage audit (`logs/render-coverage.json`).
//!
//! Records shaders that failed translation or had refused replacements, buffer/UAV
//! views the host refused or left null, dropped draws, and overall pipeline
//! compilation/cache coverage into a compact JSON report every 30 seconds.
//! Uses `try_lock` on recording paths and bounded maps (<= 256 entries) so it
//! never stalls recording workers or grows RAM during long sessions.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_SHADERS: usize = 256;
const MAX_VIEWS: usize = 128;
const FLUSH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct ShaderKey {
    stage: &'static str,
    hash: String,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct ViewKey {
    kind: &'static str,
    format: i32,
    stride_or_count: u64,
    reason: &'static str,
}

struct ViewEntry {
    count: u64,
    sample_offset_or_first: u64,
}

struct State {
    untranslated_shaders: BTreeMap<ShaderKey, (u64, String)>,
    null_views: BTreeMap<ViewKey, ViewEntry>,
    last_flush: Option<Instant>,
    last_pipeline_counts: [u64; 4],
}

impl State {
    fn new() -> Self {
        Self {
            untranslated_shaders: BTreeMap::new(),
            null_views: BTreeMap::new(),
            last_flush: None,
            last_pipeline_counts: [0; 4],
        }
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static DIRTY: AtomicBool = AtomicBool::new(false);
static DROPPED_DRAWS_TOTAL: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED_TOTAL: AtomicU64 = AtomicU64::new(0);
static NULL_VIEWS_TOTAL: AtomicU64 = AtomicU64::new(0);
static MARKED_PRECOMPILE_TOTAL: AtomicU64 = AtomicU64::new(0);
static SAVING_CREATED: AtomicBool = AtomicBool::new(false);

/// Records that a newly discovered in-world pipeline was marked for automatic
/// pre-compilation and startup preload on subsequent launches.
#[inline]
pub(crate) fn note_marked_precompile() {
    MARKED_PRECOMPILE_TOTAL.fetch_add(1, Ordering::Relaxed);
    DIRTY.store(true, Ordering::Relaxed);
}

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::new()))
}

/// Records a shader that failed translation or had its replacement refused.
pub(crate) fn note_untranslated_shader(stage: &'static str, hash: &str, reason: &str) {
    UNTRANSLATED_TOTAL.fetch_add(1, Ordering::Relaxed);
    let Ok(mut s) = state().try_lock() else { return };
    let key = ShaderKey { stage, hash: hash.to_owned() };
    if let Some((n, _)) = s.untranslated_shaders.get_mut(&key) {
        *n = n.saturating_add(1);
    } else if s.untranslated_shaders.len() < MAX_SHADERS {
        let short_reason: String = reason.chars().take(180).collect();
        s.untranslated_shaders.insert(key, (1, short_reason));
    }
    DIRTY.store(true, Ordering::Relaxed);
}

/// Records a buffer or unordered view that was left null because it was
/// off-element or refused by D3D12.
pub(crate) fn note_null_view(
    kind: &'static str,
    format: i32,
    offset_or_first: u64,
    stride_or_count: u64,
    reason: &'static str,
) {
    NULL_VIEWS_TOTAL.fetch_add(1, Ordering::Relaxed);
    let Ok(mut s) = state().try_lock() else { return };
    let key = ViewKey { kind, format, stride_or_count, reason };
    if let Some(entry) = s.null_views.get_mut(&key) {
        entry.count = entry.count.saturating_add(1);
    } else if s.null_views.len() < MAX_VIEWS {
        s.null_views.insert(
            key,
            ViewEntry { count: 1, sample_offset_or_first: offset_or_first },
        );
    }
    DIRTY.store(true, Ordering::Relaxed);
}

/// Adds draws dropped because their host pipeline was not ready or failed.
#[inline]
pub(crate) fn note_dropped_draws(count: u64) {
    if count > 0 {
        DROPPED_DRAWS_TOTAL.fetch_add(count, Ordering::Relaxed);
        DIRTY.store(true, Ordering::Relaxed);
    }
}

/// Periodically writes `logs/render-coverage.json` when coverage state changes.
/// Called from the 5-second stats reporter; internally throttled to 30 seconds.
pub(crate) fn maybe_flush() {
    let counts = crate::pipeline::host_counts();
    let now = Instant::now();
    let snapshot = {
        let Ok(mut s) = state().try_lock() else { return };
        if let Some(prev) = s.last_flush
            && now.duration_since(prev) < FLUSH_INTERVAL
        {
            return;
        }
        let counts_changed = counts != s.last_pipeline_counts;
        let was_dirty = DIRTY.swap(false, Ordering::Relaxed);
        if s.last_flush.is_some() && !was_dirty && !counts_changed {
            s.last_flush = Some(now);
            return;
        }
        s.last_flush = Some(now);
        s.last_pipeline_counts = counts;
        format_json(
            counts,
            DROPPED_DRAWS_TOTAL.load(Ordering::Relaxed),
            MARKED_PRECOMPILE_TOTAL.load(Ordering::Relaxed),
            UNTRANSLATED_TOTAL.load(Ordering::Relaxed),
            NULL_VIEWS_TOTAL.load(Ordering::Relaxed),
            &s.untranslated_shaders,
            &s.null_views,
        )
    };
    let path = report_path();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, snapshot.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
    // Periodically persist newly discovered in-world shaders & drawn pipelines
    // asynchronously so Chapter 2/new-area pipelines are guaranteed to precompile
    // automatically on the next launch even if the game exits unexpectedly.
    if crate::pipeline::created::waiting() && !SAVING_CREATED.swap(true, Ordering::AcqRel) {
        let _ = std::thread::Builder::new()
            .name("dagger-shader-autosave".into())
            .spawn(|| {
                let _ = crate::pipeline::created::save();
                SAVING_CREATED.store(false, Ordering::Release);
            });
    }
}

fn report_path() -> PathBuf {
    if let Ok(log_file) = std::env::var("DAGGER_LOG")
        && !log_file.trim().is_empty()
        && let Some(dir) = Path::new(log_file.trim()).parent()
        && dir.is_dir()
    {
        return dir.join("render-coverage.json");
    }
    let cwd_logs = Path::new("logs");
    if cwd_logs.is_dir() {
        return cwd_logs.join("render-coverage.json");
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            let Some(dir) = cur else { break };
            let candidate = dir.join("logs");
            if candidate.is_dir() {
                return candidate.join("render-coverage.json");
            }
            cur = dir.parent();
        }
    }
    PathBuf::from("render-coverage.json")
}

fn push_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn format_json(
    counts: [u64; 4],
    dropped_draws: u64,
    marked_precompile: u64,
    untranslated_total: u64,
    null_views_total: u64,
    shaders: &BTreeMap<ShaderKey, (u64, String)>,
    views: &BTreeMap<ViewKey, ViewEntry>,
) -> String {
    let mut out = String::with_capacity(1024);
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "  \"schema\": \"dagger-render-coverage-v1\",");
    let _ = writeln!(out, "  \"pipelines\": {{");
    let _ = writeln!(out, "    \"compiled_this_run\": {},", counts[0]);
    let _ = writeln!(out, "    \"loaded_from_cache\": {},", counts[1]);
    let _ = writeln!(out, "    \"compiling_now\": {},", counts[2]);
    let _ = writeln!(out, "    \"queued\": {},", counts[3]);
    let _ = writeln!(out, "    \"newly_marked_for_precompile\": {},", marked_precompile);
    let _ = writeln!(out, "    \"dropped_draws_total\": {}", dropped_draws);
    let _ = writeln!(out, "  }},");
    let _ = writeln!(out, "  \"untranslated_shaders_total\": {},", untranslated_total);
    let _ = writeln!(out, "  \"untranslated_shaders\": [");
    for (i, (k, (hits, reason))) in shaders.iter().enumerate() {
        let comma = if i + 1 < shaders.len() { "," } else { "" };
        out.push_str("    {\"stage\": ");
        push_escaped(&mut out, k.stage);
        out.push_str(", \"hash\": ");
        push_escaped(&mut out, &k.hash);
        let _ = write!(out, ", \"hits\": {hits}, \"reason\": ");
        push_escaped(&mut out, reason);
        let _ = writeln!(out, "}}{comma}");
    }
    let _ = writeln!(out, "  ],");
    let _ = writeln!(out, "  \"null_views_total\": {},", null_views_total);
    let _ = writeln!(out, "  \"null_views\": [");
    for (i, (k, e)) in views.iter().enumerate() {
        let comma = if i + 1 < views.len() { "," } else { "" };
        out.push_str("    {\"kind\": ");
        push_escaped(&mut out, k.kind);
        let _ = write!(
            out,
            ", \"dxgi_format\": {}, \"stride_or_count\": {}, \"sample_offset_or_first\": {}, \"count\": {}, \"reason\": ",
            k.format, k.stride_or_count, e.sample_offset_or_first, e.count
        );
        push_escaped(&mut out, k.reason);
        let _ = writeln!(out, "}}{comma}");
    }
    let _ = writeln!(out, "  ]");
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_clean_json() {
        let mut shaders = BTreeMap::new();
        shaders.insert(
            ShaderKey { stage: "pixel", hash: "0123456789abcdef".to_owned() },
            (3, "quote \"test\" \\ line\nend".to_owned()),
        );
        let mut views = BTreeMap::new();
        views.insert(
            ViewKey { kind: "uav_buffer", format: 0, stride_or_count: 16, reason: "off_element" },
            ViewEntry { count: 7, sample_offset_or_first: 24 },
        );
        let json = format_json([12, 5800, 0, 0], 4, 19, 3, 7, &shaders, &views);
        assert!(json.contains("\"schema\": \"dagger-render-coverage-v1\""));
        assert!(json.contains("\"loaded_from_cache\": 5800"));
        assert!(json.contains("\"newly_marked_for_precompile\": 19"));
        assert!(json.contains("quote \\\"test\\\" \\\\ line\\nend"));
        assert!(json.contains("\"kind\": \"uav_buffer\""));
        assert!(json.contains("\"count\": 7"));
    }
}
