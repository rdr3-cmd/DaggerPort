//! Snapshot hair colour and strand-width table uploads at recording time
//! Recording-time snapshot of the title's hair colour and strand-width lookup tables.
//!
//! The title fills three small textures from staging buffers every frame:
//! two with strand colours and one with strand widths. Each character/NPC
//! references row indices whose positions shift as peds stream in and out.
//! At 18–35 real FPS the title can overwrite the staging buffer before GPU
//! submission, pairing this frame's row indices with next frame's colours or
//! strand widths (causing dotted/thin/glitched hair and beards).
//!
//! Watching the 8 hair-resolve compute shaders (`CS_ResolveToGBufferTiled_0..7`)
//! and the strand-width vertex-builder (`72f552f4553fb5f9`) identifies all
//! three textures so uploads into them are snapshotted immediately at recording
//! in `crate::list`, with a lock-free steady-state fast path (0 locks/frame).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

use crate::descriptor::View;

/// Three hair tables: two strand-colour tables + one strand-width table.
const TABLE_COUNT: usize = 3;

/// The 8 strand-hair resolve compute programs (`CS_ResolveToGBufferTiled_0..7`).
const RESOLVE: [&str; 8] = [
    "1c8165626a581de4",
    "0ccc14877cbec21e",
    "a83a0864ccef9b67",
    "738350c1a01b713a",
    "d240837d597ce9d1",
    "f7fecc64e2b98ed5",
    "0c0380d9ec648626",
    "54bcc8478432ba15",
];

/// Compute shader that builds hair strand vertices from the strand-width table.
const STRAND_WIDTH: &str = "72f552f4553fb5f9";

/// Byte offsets of both hair colour table views in root descriptor table 0.
pub(crate) const VIEWS_AT: [u64; 2] = [31 * 32, 32 * 32];
const RESOLVE_VIEWS: [(usize, u64); 2] = [(0, VIEWS_AT[0]), (1, VIEWS_AT[1])];
/// Byte offset of the strand-width table view in root table 0 (240 dwords = 30 * 32).
const WIDTH_VIEWS: [(usize, u64); 1] = [(2, 30 * 32)];

struct Tables {
    slots: [AtomicUsize; TABLE_COUNT],
    forgets: AtomicU64,
    lock: Mutex<()>,
}

static TABLES: Tables = Tables::new();

impl Tables {
    const fn new() -> Tables {
        Tables {
            slots: [const { AtomicUsize::new(0) }; TABLE_COUNT],
            forgets: AtomicU64::new(0),
            lock: Mutex::new(()),
        }
    }

    #[cfg(test)]
    fn note(&self, views: [Option<View>; 2]) {
        self.note_with(|| views.clone());
    }

    /// Resolve views outside our lock and publish only the listed `(table_index, byte_offset)`
    /// slots if no resource release interleaved between lookup and publication.
    fn note_entries(&self, entries: &[(usize, u64)], mut read_view: impl FnMut(u64) -> Option<View>) {
        if entries.is_empty() {
            return;
        }
        for _ in 0..2 {
            let before = self.forgets.load(Acquire);
            let mut resolved = [None; TABLE_COUNT];
            let mut unchanged = true;
            for &(table, at) in entries {
                if table < TABLE_COUNT
                    && let Some(View::Shader(resource, _)) = read_view(at)
                {
                    resolved[table] = Some(resource);
                    if self.slots[table].load(Acquire) != resource {
                        unchanged = false;
                    }
                }
            }
            // Steady-state fast path: 0 mutex locks/frame once tables are settled.
            if unchanged && self.forgets.load(Acquire) == before {
                return;
            }
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.forgets.load(Acquire) != before {
                continue;
            }
            for (slot, resource) in self.slots.iter().zip(resolved) {
                if let Some(resource) = resource {
                    slot.store(resource, Release);
                }
            }
            return;
        }
    }

    #[cfg(test)]
    fn note_with(&self, mut read_views: impl FnMut() -> [Option<View>; 2]) {
        let mut views = [None, None];
        self.note_entries(&RESOLVE_VIEWS, |at| {
            if at == VIEWS_AT[0] {
                views = read_views();
                views[0].take()
            } else {
                views[1].take()
            }
        });
    }

    fn holds(&self, resource: usize) -> bool {
        resource != 0 && self.slots.iter().any(|t| t.load(Relaxed) == resource)
    }

    fn forget(&self, resource: usize) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.forgets.fetch_add(1, Release);
        for table in &self.slots {
            if table.load(Relaxed) == resource {
                table.store(0, Release);
            }
        }
    }
}

/// Returns the `(table_index, byte_offset)` entries in root table 0 read by `hash`.
pub(crate) fn views(hash: &str) -> &'static [(usize, u64)] {
    if RESOLVE.contains(&hash) {
        &RESOLVE_VIEWS
    } else if hash == STRAND_WIDTH {
        &WIDTH_VIEWS
    } else {
        &[]
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn resolves(hash: &str) -> bool {
    !views(hash).is_empty()
}

pub(crate) fn note_entries(entries: &[(usize, u64)], read_view: impl FnMut(u64) -> Option<View>) {
    TABLES.note_entries(entries, read_view);
}

pub(crate) fn forget(resource: usize) {
    if resource != 0 {
        TABLES.forget(resource);
    }
}

pub(crate) fn read_at_recording(footprint: bool, resource: usize) -> bool {
    let read = !footprint && TABLES.holds(resource);
    if read {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::info!("hair tables: snapshotting hair colour & strand-width uploads at recording")
        });
    }
    read
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_colour_and_strand_width_tables_independently() {
        let tables = Tables::new();
        assert!(!tables.holds(0) && !tables.holds(0x10));
        tables.note_entries(views("1c8165626a581de4"), |at| match at {
            992 => Some(View::Shader(0x10, None)),
            1024 => Some(View::Shader(0x20, None)),
            _ => None,
        });
        assert!(tables.holds(0x10) && tables.holds(0x20));

        // Recording strand-width slot 2 (30 * 32 = 960) leaves colour slots 0 & 1 intact.
        tables.note_entries(views(STRAND_WIDTH), |at| {
            assert_eq!(at, 30 * 32);
            Some(View::Shader(0x30, None))
        });
        assert!(tables.holds(0x10) && tables.holds(0x20) && tables.holds(0x30));

        // Forgetting slot 2 leaves colour tables untouched.
        tables.forget(0x30);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
    }

    #[test]
    fn interleaving_forget_never_publishes_stale_width_or_colour_table() {
        let tables = Tables::new();
        let mut live = true;
        let mut calls = 0;
        tables.note_entries(views(STRAND_WIDTH), |_| {
            calls += 1;
            if live {
                live = false;
                tables.forget(0x70);
                Some(View::Shader(0x70, None))
            } else {
                None
            }
        });
        assert_eq!(calls, 2);
        assert!(!tables.holds(0x70));
    }

    #[test]
    fn snapshots_only_non_footprint_table_uploads() {
        TABLES.note([Some(View::Shader(0x7a10, None)), Some(View::Shader(0x7a20, None))]);
        assert!(read_at_recording(false, 0x7a10) && read_at_recording(false, 0x7a20));
        assert!(!read_at_recording(true, 0x7a10));
        assert!(!read_at_recording(false, 0x7a30) && !read_at_recording(false, 0));
        forget(0x7a10);
        assert!(!read_at_recording(false, 0x7a10) && read_at_recording(false, 0x7a20));
        forget(0x7a20);
    }
}
