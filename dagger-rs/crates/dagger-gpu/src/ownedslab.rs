//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! **Slot-reusing 4 MiB slabs (`DAGGER_COPY_SLAB_REUSE`, default on):**
//! Buffers up to [`LARGEST`] (1 MiB) are segregated into two size bins
//! (`<= 256 KiB` and `> 256 KiB`) inside 4 MiB heaps. Fresh ranges from the
//! bump frontier are already zeroed by D3D12. When a placed buffer is
//! destroyed by D3D12 (after every command list and shadow reference drops
//! it), a private-data COM guard retires its range through
//! [`crate::host::retire`]. Once all in-flight GPU work finishes:
//! - Empty slabs (`live == 0 && pending_zero == 0`) are released straight
//!   back to VRAM with zero copy work.
//! - Shared (CPU write-back) slots return directly to the coalescing free
//!   list and are zeroed on CPU map when reused.
//! - GPU `DEFAULT` VRAM slots enter a pending-zero queue drained on the copy
//!   queue via [`flush_zeroes`] before `Host::signal_copies()` using a
//!   non-overlapping placed target and a 1 MiB immutable zero source buffer;
//!   only after that copy submission's GPU fence retires does the slot enter
//!   the ready free list.
//!
//! This packs live copies to ~95% density inside 4 MiB slabs and eliminates
//! the bump-allocator stranded-heap inflation on 8 GB GPUs while keeping
//! every newly placed copy indistinguishable from a fresh zeroed buffer.
//! Set `DAGGER_COPY_SLAB_REUSE=0` to revert to the legacy bump-only mode.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Acquire, AcqRel, Relaxed, Release}};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    ID3D12Heap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Legacy bump-mode heap size.
const HEAP: u64 = 16 << 20;
/// Smaller legacy bump-mode heap on `< 10 GiB` GPUs.
const HEAP_TIGHT: u64 = 8 << 20;
/// Slot-reusing slab size (4 MiB): releases idle VRAM quickly while holding
/// 4..64 copies per slab at ~95% packing.
const REUSE_HEAP: u64 = 4 << 20;
/// Boundary between small-copy bin (`<= 256 KiB`) and medium-copy bin (`> 256 KiB`).
const SMALL_BIN_MAX: u64 = 256 << 10;
/// Number of size-segregated bins in [`ReusePool`].
const REUSE_BINS: usize = 2;
/// The largest copy placed: one reuse slab holds 4 of them, legacy holds 16.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// Legacy bump-mode slack.
const SLACK: u64 = 64 << 20;
/// Legacy tight-card slack.
const SLACK_TIGHT: u64 = 16 << 20;

/// Whether slot-reusing 4 MiB slabs are enabled (`DAGGER_COPY_SLAB_REUSE`, default on).
fn reuse_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "DAGGER_COPY_SLAB_REUSE", "reuse 4 MiB copy slabs")
}

/// The bytes of copies placed and alive, and of the heaps that hold them.
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept`, given back when the heap is released.
struct Book {
    counts: &'static Counts,
    heap_size: u64,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.heap_size, Relaxed);
    }
}

/// A copy's lifetime handle held on [`crate::shadow::Shadow`].
/// In legacy bump mode it tracks live bytes and keeps the heap's `Book` alive.
/// In reuse mode the COM private-data guard attached to the `ID3D12Resource`
/// owns the slot lifetime so staging/command-list holds cannot free it early.
pub(crate) struct Placed {
    inner: PlacedInner,
}

enum PlacedInner {
    Bump { book: Arc<Book>, bytes: u64 },
    Managed,
}

impl Drop for Placed {
    fn drop(&mut self) {
        if let PlacedInner::Bump { book, bytes } = &self.inner {
            book.counts.live.fetch_sub(*bytes, Relaxed);
        }
    }
}

// ============================================================================
// Slot-Reusing 4 MiB Copy Slab Allocator
// ============================================================================

#[inline]
fn bin_for(bytes: u64) -> usize {
    usize::from(bytes > SMALL_BIN_MAX)
}

/// One 4 MiB slab with monotonic never-used bump frontier (`next`) and a
/// coalescing map of GPU-retired, already-zeroed free slots (`free`).
struct ReuseSlab<H> {
    id: u64,
    heap: H,
    heap_size: u64,
    next: u64,
    free: BTreeMap<u64, u64>,
    live_bytes: u64,
    pending_zero: u64,
    _book: Arc<Book>,
}

impl<H> ReuseSlab<H> {
    fn new(id: u64, heap: H, heap_size: u64, book: Arc<Book>) -> Self {
        Self {
            id,
            heap,
            heap_size,
            next: 0,
            free: BTreeMap::new(),
            live_bytes: 0,
            pending_zero: 0,
            _book: book,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.live_bytes == 0 && self.pending_zero == 0
    }

    /// Largest single contiguous allocation currently satisfiable in this slab.
    #[inline]
    fn max_avail(&self) -> u64 {
        let fresh = self.heap_size.saturating_sub(self.next);
        let max_free = self.free.values().copied().max().unwrap_or(0);
        fresh.max(max_free)
    }

    /// Best-fit allocation from already-zeroed freed slots.
    fn take_free(&mut self, bytes: u64) -> Option<u64> {
        let mut best: Option<(u64, u64)> = None;
        for (&at, &len) in &self.free {
            if len >= bytes && best.is_none_or(|(_, best_len)| len < best_len) {
                best = Some((at, len));
                if len == bytes {
                    break;
                }
            }
        }
        let (at, len) = best?;
        self.free.remove(&at);
        if len > bytes {
            self.free.insert(at + bytes, len - bytes);
        }
        self.live_bytes += bytes;
        Some(at)
    }

    /// Bump allocation from never-used (D3D12 pre-zeroed) tail of the slab.
    fn take_fresh(&mut self, bytes: u64) -> Option<u64> {
        let (at, end) = fit_in(self.next, bytes, self.heap_size)?;
        self.next = end;
        self.live_bytes += bytes;
        Some(at)
    }

    /// Returns a retired & zeroed slot back to `free`, coalescing with neighbors.
    /// Does NOT pull `next` backward so `reused` tracking remains exact for
    /// shared heaps that zero synchronously on reuse.
    fn give_free(&mut self, mut at: u64, mut len: u64) {
        if let Some((&before, &before_len)) = self.free.range(..at).next_back()
            && before + before_len == at
        {
            self.free.remove(&before);
            at = before;
            len += before_len;
        }
        if let Some(&after_len) = self.free.get(&(at + len)) {
            self.free.remove(&(at + len));
            len += after_len;
        }
        self.free.insert(at, len);
    }
}

/// Slab wrapper with lock-free atomic metadata (`live_bytes`, `max_avail`, `empty`)
/// so [`ReusePool::try_take_existing`] and pruning scan hundreds of slabs with
/// zero inner slab mutex locks!
struct SlabEntry<H> {
    id: u64,
    live_bytes: AtomicU64,
    max_avail: AtomicU64,
    empty: AtomicBool,
    inner: Mutex<ReuseSlab<H>>,
}

impl<H> SlabEntry<H> {
    fn new(slab: ReuseSlab<H>) -> Self {
        let id = slab.id;
        let live_bytes = slab.live_bytes;
        let max_avail = slab.max_avail();
        let empty = slab.is_empty();
        Self {
            id,
            live_bytes: AtomicU64::new(live_bytes),
            max_avail: AtomicU64::new(max_avail),
            empty: AtomicBool::new(empty),
            inner: Mutex::new(slab),
        }
    }

    #[inline]
    fn sync(&self, s: &ReuseSlab<H>) {
        self.live_bytes.store(s.live_bytes, Relaxed);
        self.max_avail.store(s.max_avail(), Relaxed);
        self.empty.store(s.is_empty(), Relaxed);
    }
}

/// Result of taking a slot from a [`ReusePool`].
struct ReuseTake<H> {
    slab: Arc<SlabEntry<H>>,
    heap: H,
    offset: u64,
    bytes: u64,
    bin: usize,
    shared: bool,
    reused: bool,
}

/// Size-segregated pool of 4 MiB slot-reusing slabs.
/// Lock order is strictly `ReusePool -> SlabEntry::inner` (never reverse).
struct ReusePool<H> {
    counts: &'static Counts,
    shared: bool,
    next_id: u64,
    bins: [Vec<Arc<SlabEntry<H>>>; REUSE_BINS],
}

impl<H: Clone> ReusePool<H> {
    const fn new(counts: &'static Counts, shared: bool) -> Self {
        Self {
            counts,
            shared,
            next_id: 1,
            bins: [Vec::new(), Vec::new()],
        }
    }

    /// Tries to allocate from existing slabs (fullest slab first so long-lived
    /// buffers compact together and sparse slabs drain empty). Uses lock-free
    /// atomic slab metadata to avoid acquiring hundreds of slab mutexes per alloc.
    fn try_take_existing(&mut self, bytes: u64) -> Option<ReuseTake<H>> {
        let bin = bin_for(bytes);
        let list = &self.bins[bin];
        let mut best_idx: Option<(usize, u64)> = None;
        for (idx, entry) in list.iter().enumerate() {
            if entry.max_avail.load(Relaxed) >= bytes {
                let live = entry.live_bytes.load(Relaxed);
                if best_idx.is_none_or(|(_, best_live)| live > best_live) {
                    best_idx = Some((idx, live));
                }
            }
        }
        let (idx, _) = best_idx?;
        let slab_arc = list[idx].clone();
        let mut s = slab_arc.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (offset, reused) = if let Some(at) = s.take_free(bytes) {
            (at, true)
        } else if let Some(at) = s.take_fresh(bytes) {
            (at, false)
        } else {
            slab_arc.sync(&s);
            return None;
        };
        let heap = s.heap.clone();
        slab_arc.sync(&s);
        drop(s);
        self.counts.live.fetch_add(bytes, Relaxed);
        Some(ReuseTake {
            slab: slab_arc,
            heap,
            offset,
            bytes,
            bin,
            shared: self.shared,
            reused,
        })
    }

    /// Installs a freshly created 4 MiB heap and takes the first `bytes` from it.
    fn install_new(&mut self, heap: H, heap_size: u64, bytes: u64) -> Option<ReuseTake<H>> {
        let bin = bin_for(bytes);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.counts.kept.fetch_add(heap_size, Relaxed);
        let book = Arc::new(Book { counts: self.counts, heap_size });
        let mut slab = ReuseSlab::new(id, heap.clone(), heap_size, book);
        let offset = slab.take_fresh(bytes)?;
        let slab_arc = Arc::new(SlabEntry::new(slab));
        self.bins[bin].push(slab_arc.clone());
        self.counts.live.fetch_add(bytes, Relaxed);
        Some(ReuseTake {
            slab: slab_arc,
            heap,
            offset,
            bytes,
            bin,
            shared: self.shared,
            reused: false,
        })
    }

    /// Unconditionally removes `slab_id` from `bins[bin]` when completely empty.
    fn remove_empty_slab(&mut self, bin: usize, slab_id: u64) {
        let list = &mut self.bins[bin];
        if let Some(i) = list.iter().position(|entry| entry.id == slab_id) {
            list.swap_remove(i);
        }
    }

    /// Removes `slab_id` from `bins[bin]` if it is still completely empty and
    /// either `drop_all_empty` is true (reclaiming / over budget) or at least
    /// one other empty spare slab already exists in that bin.
    fn prune_if_empty(&mut self, bin: usize, slab_id: u64, drop_all_empty: bool) {
        let list = &mut self.bins[bin];
        let mut empty_others = 0usize;
        let mut target_idx = None;
        for (i, entry) in list.iter().enumerate() {
            if entry.id == slab_id {
                let s = entry.inner.lock().unwrap_or_else(|e| e.into_inner());
                if s.is_empty() {
                    target_idx = Some(i);
                }
            } else if entry.empty.load(Relaxed) {
                empty_others += 1;
            }
        }
        if let Some(i) = target_idx
            && (drop_all_empty || empty_others >= 1)
        {
            list.swap_remove(i);
        }
    }
    /// Drops all completely empty spare slabs from every bin and returns them so
    /// the caller can drop their `ID3D12Heap`s outside the pool lock.
    fn drain_empty_slabs(&mut self) -> Vec<Arc<SlabEntry<H>>> {
        let mut dropped = Vec::new();
        for list in &mut self.bins {
            let mut i = 0;
            while i < list.len() {
                let is_empty = if list[i].empty.load(Relaxed) {
                    list[i].inner.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                } else {
                    false
                };
                if is_empty {
                    dropped.push(list.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }
        dropped
    }
}

static REUSE_VRAM: Mutex<ReusePool<ID3D12Heap>> = Mutex::new(ReusePool::new(&COUNTS, false));
static REUSE_SHARED: Mutex<ReusePool<ID3D12Heap>> = Mutex::new(ReusePool::new(&SHARED_COUNTS, true));

/// Reclaims any completely empty spare copy slabs immediately under VRAM pressure
/// (`reclaiming` or `over_budget`), releasing their `ID3D12Heap`s outside the pool lock.
pub(crate) fn sweep() {
    if !reuse_enabled() {
        return;
    }
    if !crate::cardmem::reclaiming() && !crate::cardmem::over_budget() {
        return;
    }
    let dropped_vram = REUSE_VRAM.lock().unwrap_or_else(|e| e.into_inner()).drain_empty_slabs();
    drop(dropped_vram);
    let dropped_shared = REUSE_SHARED.lock().unwrap_or_else(|e| e.into_inner()).drain_empty_slabs();
    drop(dropped_shared);
}

fn reuse_pool(shared: bool) -> &'static Mutex<ReusePool<ID3D12Heap>> {
    if shared { &REUSE_SHARED } else { &REUSE_VRAM }
}

fn take_reuse(size: u64, shared: bool) -> Option<ReuseTake<ID3D12Heap>> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let bytes = size.next_multiple_of(ALIGN);
    let pool = reuse_pool(shared);
    if let Some(take) = pool.lock().unwrap_or_else(|e| e.into_inner()).try_take_existing(bytes) {
        return Some(take);
    }
    // Create the 4 MiB D3D12 heap outside the pool lock so other render threads never stall.
    let heap = make(shared, REUSE_HEAP)?;
    let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    guard.install_new(heap, REUSE_HEAP, bytes)
}

fn try_prune_empty(shared: bool, bin: usize, slab_id: u64) {
    let drop_all = crate::cardmem::reclaiming() || crate::cardmem::over_budget();
    reuse_pool(shared)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .prune_if_empty(bin, slab_id, drop_all);
}

/// Frees a slot that was NEVER published to any GPU command list (e.g. failed
/// `CreatePlacedResource` or failed `SetPrivateDataInterface`).
fn abort_reuse_take(take: ReuseTake<ID3D12Heap>) {
    let counts = if take.shared { &SHARED_COUNTS } else { &COUNTS };
    counts.live.fetch_sub(take.bytes, Relaxed);
    let (slab_id, empty) = {
        let mut s = take.slab.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.live_bytes = s.live_bytes.saturating_sub(take.bytes);
        s.give_free(take.offset, take.bytes);
        take.slab.sync(&s);
        (s.id, s.is_empty())
    };
    if empty {
        try_prune_empty(take.shared, take.bin, slab_id);
    }
}

/// GPU-retired slot waiting for either instant CPU release (shared) or batched
/// GPU zero-fill (`DEFAULT` VRAM) before returning to `slab.free`.
struct RetiredSlot {
    slab: Arc<SlabEntry<ID3D12Heap>>,
    offset: u64,
    bytes: u64,
    bin: usize,
    shared: bool,
}

impl Drop for RetiredSlot {
    fn drop(&mut self) {
        let queue_zero = {
            // Lock order is strictly `Pool -> Slab` so empty-slab removal is atomic
            // with respect to concurrent allocations and never leaves unzeroed holes.
            let mut pool = reuse_pool(self.shared).lock().unwrap_or_else(|e| e.into_inner());
            let (slab_id, is_empty, need_zero) = {
                let mut s = self.slab.inner.lock().unwrap_or_else(|e| e.into_inner());
                s.live_bytes = s.live_bytes.saturating_sub(self.bytes);
                let out = if s.is_empty() {
                    if self.shared {
                        s.give_free(self.offset, self.bytes);
                    }
                    (s.id, true, false)
                } else if self.shared {
                    s.give_free(self.offset, self.bytes);
                    (s.id, false, false)
                } else {
                    s.pending_zero += 1;
                    (s.id, false, true)
                };
                self.slab.sync(&s);
                out
            };
            if is_empty {
                if self.shared {
                    let drop_all = crate::cardmem::reclaiming() || crate::cardmem::over_budget();
                    pool.prune_if_empty(self.bin, slab_id, drop_all);
                } else {
                    // Empty VRAM slab: drop immediately so 4 MiB returns to Windows
                    // with zero GPU zero-fill cost and zero unzeroed slots left behind.
                    pool.remove_empty_slab(self.bin, slab_id);
                }
            }
            need_zero
        };
        if queue_zero {
            let mut q = PENDING_ZERO.lock().unwrap_or_else(|e| e.into_inner());
            q.push(PendingZero {
                slab: self.slab.clone(),
                offset: self.offset,
                bytes: self.bytes,
                bin: self.bin,
            });
            HAS_PENDING_ZERO.store(true, Release);
        }
    }
}

struct PendingZero {
    slab: Arc<SlabEntry<ID3D12Heap>>,
    offset: u64,
    bytes: u64,
    bin: usize,
}

/// Cap zero-fill placed-resource creations per submission so large loading or
/// garage deallocation bursts never hitch the hot `Host::submit` thread.
const MAX_ZERO_BATCH: usize = 24;

static HAS_PENDING_ZERO: AtomicBool = AtomicBool::new(false);
static PENDING_ZERO: Mutex<Vec<PendingZero>> = Mutex::new(Vec::new());

/// Persistent 1 MiB zeroed `DEFAULT` VRAM buffer used as the immutable source
/// for copy-queue `CopyBufferRegion` zero-fills of reused slab slots.
static ZERO_SRC: OnceLock<Option<ID3D12Resource>> = OnceLock::new();

fn zero_source(host: &crate::host::Host) -> Option<&'static ID3D12Resource> {
    ZERO_SRC
        .get_or_init(|| {
            let props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: LARGEST,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            };
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: freshly created committed DEFAULT buffer starts zeroed by D3D12.
            let made = unsafe {
                host.device.CreateCommittedResource(
                    &props,
                    windows::Win32::Graphics::Direct3D12::D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut res,
                )
            };
            let buf = made.ok().and(res)?;
            crate::host::name(&buf, || "ownedslab zero source (1 MiB)".to_owned());
            Some(buf)
        })
        .as_ref()
}

struct ZeroedItem {
    slab: Arc<SlabEntry<ID3D12Heap>>,
    offset: u64,
    bytes: u64,
    bin: usize,
    _target: ID3D12Resource,
}

struct ZeroedBatch {
    items: Vec<ZeroedItem>,
}

impl Drop for ZeroedBatch {
    fn drop(&mut self) {
        for item in self.items.drain(..) {
            // Destroy temporary non-overlapping placed target BEFORE publishing
            // `[offset, offset + bytes)` back to `free` so no subsequent placed
            // buffer can ever alias a live D3D12 resource object (<= 24/batch).
            let ZeroedItem { slab, offset, bytes, bin, _target } = item;
            drop(_target);
            let (slab_id, empty) = {
                let mut s = slab.inner.lock().unwrap_or_else(|e| e.into_inner());
                s.pending_zero = s.pending_zero.saturating_sub(1);
                s.give_free(offset, bytes);
                slab.sync(&s);
                (s.id, s.is_empty())
            };
            if empty {
                try_prune_empty(false, bin, slab_id);
            }
        }
    }
}

/// Drains up to [`MAX_ZERO_BATCH`] GPU-retired VRAM slab slots and schedules
/// batched copy-queue zero-fills ahead of `Host::signal_copies()` in `Host::submit`.
/// Each zeroed slot enters the ready free list only after `submission`'s GPU fence completes.
pub(crate) fn flush_zeroes(host: &crate::host::Host, submission: u64) {
    if !HAS_PENDING_ZERO.load(Acquire) {
        return;
    }
    let pending: Vec<PendingZero> = {
        let mut q = PENDING_ZERO.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() <= MAX_ZERO_BATCH {
            HAS_PENDING_ZERO.store(false, Release);
            std::mem::take(&mut *q)
        } else {
            let take: Vec<_> = q.drain(..MAX_ZERO_BATCH).collect();
            HAS_PENDING_ZERO.store(true, Release);
            take
        }
    };
    if pending.is_empty() {
        return;
    }
    let Some(zero_src) = zero_source(host) else {
        // Extreme OOM: decrement pending_zero without returning dirty ranges so slabs can still drop when empty.
        for p in pending {
            let (slab_id, empty) = {
                let mut s = p.slab.inner.lock().unwrap_or_else(|e| e.into_inner());
                s.pending_zero = s.pending_zero.saturating_sub(1);
                p.slab.sync(&s);
                (s.id, s.is_empty())
            };
            if empty {
                try_prune_empty(false, p.bin, slab_id);
            }
        }
        return;
    };
    let mut copies = Vec::with_capacity(pending.len());
    let mut batch = Vec::with_capacity(pending.len());
    for p in pending {
        // Fast skip: whenever atomic `live_bytes == 0`, skip GPU zero-fill for EVERY
        // pending slot on this empty slab (even when multiple slots freed in one burst)
        // and drop the slab from `REUSE_VRAM` the moment `pending_zero` reaches 0!
        let skipped = if p.slab.live_bytes.load(Relaxed) == 0 {
            let mut pool = REUSE_VRAM.lock().unwrap_or_else(|e| e.into_inner());
            let (was_empty_live, drop_slab_id) = {
                let mut s = p.slab.inner.lock().unwrap_or_else(|e| e.into_inner());
                if s.live_bytes == 0 {
                    s.pending_zero = s.pending_zero.saturating_sub(1);
                    p.slab.sync(&s);
                    (true, (s.pending_zero == 0).then_some(s.id))
                } else {
                    (false, None)
                }
            };
            if let Some(slab_id) = drop_slab_id {
                pool.remove_empty_slab(p.bin, slab_id);
            }
            was_empty_live
        } else {
            false
        };
        if skipped {
            continue;
        }
        let heap = {
            let s = p.slab.inner.lock().unwrap_or_else(|e| e.into_inner());
            s.heap.clone()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: p.bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut target: Option<ID3D12Resource> = None;
        // SAFETY: `[p.offset, p.offset + p.bytes)` is strictly disjoint from all live
        // buffers in `heap` because the old resource was destroyed and GPU-retired.
        let placed = unsafe {
            host.device.CreatePlacedResource(&heap, p.offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut target)
        };
        if let Some(target) = placed.ok().and(target) {
            copies.push(crate::host::CopyUp {
                class: crate::host::CopyClass::Taken,
                to: target.clone(),
                from: zero_src.clone(),
                offset: 0,
                at: 0,
                len: p.bytes,
            });
            batch.push(ZeroedItem {
                slab: p.slab,
                offset: p.offset,
                bytes: p.bytes,
                bin: p.bin,
                _target: target,
            });
        } else {
            // Placement failed: do not return unzeroed range, just release pending_zero.
            let (slab_id, empty) = {
                let mut s = p.slab.inner.lock().unwrap_or_else(|e| e.into_inner());
                s.pending_zero = s.pending_zero.saturating_sub(1);
                p.slab.sync(&s);
                (s.id, s.is_empty())
            };
            if empty {
                try_prune_empty(false, p.bin, slab_id);
            }
        }
    }
    if !copies.is_empty() {
        host.copy_send(submission, &copies);
        crate::host::retire(ZeroedBatch { items: batch });
    }
}

/// Minimal COM private-data object attached to each reuse-slab `ID3D12Resource`.
/// Released by D3D12 only when the last COM reference to the resource is dropped.
#[repr(C)]
struct SlotGuard {
    methods: &'static SlotGuardMethods,
    refs: AtomicU32,
    slot: Option<RetiredSlot>,
}

#[repr(C)]
struct SlotGuardMethods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static SLOT_GUARD_METHODS: SlotGuardMethods = SlotGuardMethods {
    query: SlotGuard::query,
    add_ref: SlotGuard::add_ref,
    release: SlotGuard::release,
};

const SLOT_GUARD_KEY: GUID = GUID::from_u128(0x4a7e_91c2_3f08_4d61_b5e3_820c_9f41_7b2a);

impl SlotGuard {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: `this` is a live `SlotGuard`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                SlotGuard::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `SlotGuard`.
        unsafe { &*this.cast::<SlotGuard>() }.refs.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `SlotGuard`.
        let left = unsafe { &*this.cast::<SlotGuard>() }.refs.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            // SAFETY: created by `Box::into_raw` in `attach_slot_guard`.
            let mut guard = unsafe { Box::from_raw(this.cast::<SlotGuard>()) };
            if let Some(slot) = guard.slot.take() {
                let counts = if slot.shared { &SHARED_COUNTS } else { &COUNTS };
                counts.live.fetch_sub(slot.bytes, Relaxed);
                crate::host::retire(slot);
            }
        }
        left
    }
}

fn attach_slot_guard(buffer: &ID3D12Resource, take: ReuseTake<ID3D12Heap>) -> bool {
    let slot = RetiredSlot {
        slab: take.slab.clone(),
        offset: take.offset,
        bytes: take.bytes,
        bin: take.bin,
        shared: take.shared,
    };
    let raw = Box::into_raw(Box::new(SlotGuard {
        methods: &SLOT_GUARD_METHODS,
        refs: AtomicU32::new(1),
        slot: Some(slot),
    }));
    // SAFETY: `raw` is a valid COM object with refcount 1; `IUnknown::from_raw` owns it.
    let unknown = unsafe { IUnknown::from_raw(raw.cast()) };
    // SAFETY: `buffer` is a live D3D12 resource.
    if unsafe { buffer.SetPrivateDataInterface(&SLOT_GUARD_KEY, &unknown) }.is_ok() {
        true
    } else {
        // Disarm before `unknown` drops so we cleanly abort via `abort_reuse_take`.
        // SAFETY: `raw` is still alive (`unknown` holds refcount 1) and unique here.
        unsafe { (*raw).slot = None };
        drop(unknown);
        abort_reuse_take(take);
        false
    }
}

// ============================================================================
// Legacy Bump-Only Allocator (retained for `DAGGER_COPY_SLAB_REUSE=0`)
// ============================================================================

/// Where in a heap of `heap_size` bytes whose next free offset is `next` a
/// buffer of `size` bytes goes (the offset, and the next free one after it);
/// `None` if it does not fit.
fn fit_in(next: u64, size: u64, heap_size: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= heap_size).then_some((at, end))
}

#[cfg(test)]
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    fit_in(next, size, HEAP)
}

/// Whether one more heap of `heap_size` bytes may be made in legacy bump mode.
fn may_grow_with(live: u64, kept: u64, size: u64, heap_size: u64, slack: u64, tight: bool) -> bool {
    let total_live = live.saturating_add(size);
    let cap = if tight {
        total_live
            .saturating_add(total_live / 2)
            .saturating_add(slack)
    } else {
        total_live.saturating_mul(2).saturating_add(slack)
    };
    kept.saturating_add(heap_size) <= cap
}

struct Now<H> {
    heap: H,
    next: u64,
    heap_size: u64,
    book: Arc<Book>,
}

struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

impl<H: Clone> Slabs<H> {
    fn place_with(
        &mut self,
        size: u64,
        heap_size: u64,
        slack: u64,
        tight: bool,
        make: impl FnOnce() -> Option<H>,
    ) -> Option<(H, u64, Placed)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        let counts = self.counts;
        if let Some(n) = self.now.as_mut()
            && let Some((at, end)) = fit_in(n.next, bytes, n.heap_size)
        {
            n.next = end;
            counts.live.fetch_add(bytes, Relaxed);
            let placed = Placed {
                inner: PlacedInner::Bump {
                    book: n.book.clone(),
                    bytes,
                },
            };
            return Some((n.heap.clone(), at, placed));
        }
        self.now = None;
        if !may_grow_with(
            counts.live.load(Relaxed),
            counts.kept.load(Relaxed),
            bytes,
            heap_size,
            slack,
            tight,
        ) {
            return None;
        }
        let heap = make()?;
        counts.kept.fetch_add(heap_size, Relaxed);
        let book = Arc::new(Book { counts, heap_size });
        let (at, end) = fit_in(0, bytes, heap_size)?;
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            inner: PlacedInner::Bump {
                book: book.clone(),
                bytes,
            },
        };
        self.now = Some(Now {
            heap: heap.clone(),
            next: end,
            heap_size,
            book,
        });
        Some((heap, at, placed))
    }

    fn place(&mut self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        self.place_with(size, HEAP, SLACK, false, make)
    }
}

static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs { counts: &COUNTS, now: None });
static SHARED: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs { counts: &SHARED_COUNTS, now: None });

fn place_bump(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    let tight = crate::cardmem::tight_budget();
    let (heap_size, slack) = if tight { (HEAP_TIGHT, SLACK_TIGHT) } else { (HEAP, SLACK) };
    SLABS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .place_with(size, heap_size, slack, tight, || make(false, heap_size))
}

/// Places an owned GPU-only title buffer (`ID3D12Device10::CreatePlacedResource2`)
/// into a reusable 4 MiB copy slab (or legacy bump slab when `DAGGER_COPY_SLAB_REUSE=0`).
#[allow(dead_code)]
pub(crate) fn owned_buffer(size: u64) -> Option<(ID3D12Resource, Placed)> {
    owned_buffer_in(size, false)
}

/// Like [`owned_buffer`], placing into L0 shared slabs when `shared` is `true`
/// so `< 10 GiB` GPUs keep dedicated VRAM free for render targets and textures.
#[allow(dead_code)]
pub(crate) fn owned_buffer_in(size: u64, shared: bool) -> Option<(ID3D12Resource, Placed)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let host = crate::host::host()?;
    if reuse_enabled() {
        let take = take_reuse(size, shared)?;
        let reused = take.reused;
        let Some(buffer) = host
            .owned_title_buffer(size, Some((&take.heap, take.offset)))
            .filter(|b| crate::poolheap::hold(b, &take.heap))
        else {
            abort_reuse_take(take);
            return None;
        };
        if shared && reused {
            let mut ptr = std::ptr::null_mut();
            // SAFETY: fresh placed buffer in CPU-visible WRITE_BACK heap; disjoint from all live buffers.
            if unsafe { buffer.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
                abort_reuse_take(take);
                return None;
            }
            // SAFETY: `ptr` points to `size` writable bytes of this buffer.
            unsafe {
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, size as usize);
                buffer.Unmap(0, None);
            }
        }
        if !attach_slot_guard(&buffer, take) {
            return None;
        }
        Some((buffer, Placed { inner: PlacedInner::Managed }))
    } else {
        let (heap, offset, placed) = if shared {
            SHARED.lock().unwrap_or_else(|e| e.into_inner()).place(size, || make(true, HEAP))?
        } else {
            place_bump(size)?
        };
        let buffer = host
            .owned_title_buffer(size, Some((&heap, offset)))
            .filter(|b| crate::poolheap::hold(b, &heap))?;
        Some((buffer, placed))
    }
}

/// Retains the heap on the resource itself before publishing it, including when
/// it is a staging buffer whose lifetime can extend past the shadow's.
pub(crate) fn shadow_buffer(size: u64, shared: bool) -> Option<(ID3D12Resource, Placed)> {
    static ON: OnceLock<bool> = OnceLock::new();
    if size == 0 || size > LARGEST || !crate::perf_flags::env_bool(&ON, "DAGGER_SHADOW_SLABS", "pool small shadow buffers") {
        return None;
    }
    let host = crate::host::host()?;
    if reuse_enabled() {
        let take = take_reuse(size, shared)?;
        let reused = take.reused;
        let Some(buffer) = host
            .uav_buffer_from(&take.heap, take.offset, size)
            .filter(|b| crate::poolheap::hold(b, &take.heap))
        else {
            abort_reuse_take(take);
            return None;
        };
        // Shared write-back slabs zero synchronously on reuse (no GPU queue overhead).
        if shared && reused {
            let mut ptr = std::ptr::null_mut();
            // SAFETY: fresh placed buffer in CPU-visible WRITE_BACK heap; disjoint from all live buffers.
            if unsafe { buffer.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
                abort_reuse_take(take);
                return None;
            }
            // SAFETY: `ptr` points to `size` writable bytes of this buffer.
            unsafe {
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, size as usize);
                buffer.Unmap(0, None);
            }
        }
        if !attach_slot_guard(&buffer, take) {
            return None;
        }
        crate::host::note_buffer(if shared { "shared" } else { "unordered access" }, &buffer, size);
        Some((buffer, Placed { inner: PlacedInner::Managed }))
    } else {
        let (heap, offset, placed) = if shared {
            SHARED.lock().unwrap_or_else(|e| e.into_inner()).place(size, || make(true, HEAP))?
        } else {
            place_bump(size)?
        };
        let buffer = host.uav_buffer_from(&heap, offset, size)?;
        if !crate::poolheap::hold(&buffer, &heap) {
            return None;
        }
        crate::host::note_buffer(if shared { "shared" } else { "unordered access" }, &buffer, size);
        Some((buffer, placed))
    }
}

fn properties(shared: bool) -> D3D12_HEAP_PROPERTIES {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    };
    if shared {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    } else {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
    }
}

fn make(shared: bool, heap_size: u64) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let counts = if shared { &SHARED_COUNTS } else { &COUNTS };
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: properties(shared),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
        SAID[usize::from(shared)].call_once(|| {
            tracing::warn!(error = ?made.err(), shared, "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || if shared { "shared buffer copies".to_owned() } else { "GPU buffer copies".to_owned() });
    tracing::debug!(
        shared,
        heap_mb = heap_size >> 20,
        live_mb = counts.live.load(Relaxed) >> 20,
        kept_mb = (counts.kept.load(Relaxed) + heap_size) >> 20,
        "host copies: a heap made for buffer copies"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn shared_placements_match_the_committed_buffer_mapping_and_have_their_own_budget() {
        use windows::Win32::Graphics::Direct3D12::*;
        let shared = properties(true);
        assert_eq!(shared.Type, D3D12_HEAP_TYPE_CUSTOM);
        assert_eq!(shared.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
        assert_eq!(shared.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
        assert_eq!(properties(false).Type, D3D12_HEAP_TYPE_DEFAULT);
        assert!(!std::ptr::eq(&COUNTS, &SHARED_COUNTS));
        assert!(shadow_buffer(0, true).is_none());
        assert!(shadow_buffer(LARGEST + 1, false).is_none());
        assert!(owned_buffer(0).is_none());
        assert!(owned_buffer(LARGEST + 1).is_none());
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        const { assert!(LARGEST <= REUSE_HEAP / 4) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }

    #[test]
    fn tight_card_slabs_use_smaller_heaps_and_tighter_bound() {
        const { assert!(LARGEST <= HEAP_TIGHT / 8) };
        let c = counts();
        let mut slabs = Slabs::<u32> { counts: c, now: None };
        let mut pinned = Vec::new();
        for i in 0..10u32 {
            let mut batch = Vec::new();
            for j in 0..8u32 {
                if let Some((_, _, p)) = slabs.place_with(LARGEST, HEAP_TIGHT, SLACK_TIGHT, true, || Some(i * 8 + j)) {
                    if j == 0 {
                        pinned.push(p);
                    } else {
                        batch.push(p);
                    }
                }
            }
            drop(batch);
            let live = c.live.load(Relaxed);
            let kept = c.kept.load(Relaxed);
            assert!(
                kept <= live + live / 2 + SLACK_TIGHT + HEAP_TIGHT,
                "tight slab kept {kept} exceeded bound for live {live}"
            );
        }
        slabs.now = None;
        drop(pinned);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed)), (0, 0));
    }

    #[test]
    fn reuse_slabs_coalesce_free_slots_and_pack_pinned_copies_tightly() {
        let c = counts();
        let mut pool = ReusePool::<u32>::new(c, false);
        let mut next_heap = 1u32;
        let alloc = |pool: &mut ReusePool<u32>, next_heap: &mut u32, size: u64| -> ReuseTake<u32> {
            let bytes = size.next_multiple_of(ALIGN);
            pool.try_take_existing(bytes).unwrap_or_else(|| {
                let h = *next_heap;
                *next_heap += 1;
                pool.install_new(h, REUSE_HEAP, bytes).unwrap()
            })
        };
        let release = |pool: &mut ReusePool<u32>, t: ReuseTake<u32>, drop_all: bool| {
            c.live.fetch_sub(t.bytes, Relaxed);
            let (id, empty) = {
                let mut s = t.slab.inner.lock().unwrap();
                s.live_bytes -= t.bytes;
                s.give_free(t.offset, t.bytes);
                t.slab.sync(&s);
                (s.id, s.is_empty())
            };
            if empty {
                pool.prune_if_empty(t.bin, id, drop_all);
            }
        };

        // 1. Adjacent 64 KiB slots coalesce back into 128 KiB and are marked `reused`.
        let a = alloc(&mut pool, &mut next_heap, ALIGN);
        let b = alloc(&mut pool, &mut next_heap, ALIGN);
        assert!(!a.reused && !b.reused);
        assert_eq!((a.offset, b.offset), (0, ALIGN));
        release(&mut pool, a, false);
        release(&mut pool, b, false);
        let ab = alloc(&mut pool, &mut next_heap, 2 * ALIGN);
        assert!(ab.reused);
        assert_eq!(ab.offset, 0);
        release(&mut pool, ab, true);
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed)), (0, 0));

        // 2. Heavy churn with 1-in-8 permanent copies packs near ~95%+ density instead of ballooning.
        let mut pinned = Vec::new();
        let mut transient = Vec::new();
        for n in 0..2048u32 {
            let t = alloc(&mut pool, &mut next_heap, ALIGN);
            if n % 8 == 0 {
                pinned.push(t);
            } else {
                transient.push(t);
            }
            if transient.len() >= 16 {
                for old in transient.drain(..) {
                    release(&mut pool, old, true);
                }
            }
        }
        for old in transient.drain(..) {
            release(&mut pool, old, true);
        }
        let live = c.live.load(Relaxed);
        let kept = c.kept.load(Relaxed);
        // 256 pinned * 64 KiB = 16 MiB live; reuse slabs should hold <= 20 MiB total (<= 1.25x!).
        assert_eq!(live, 256 * ALIGN);
        assert!(
            kept <= live + REUSE_HEAP,
            "reuse slabs fragmented: live={live}, kept={kept}"
        );
        for p in pinned {
            release(&mut pool, p, true);
        }
        assert_eq!((c.live.load(Relaxed), c.kept.load(Relaxed)), (0, 0));
    }

    #[test]
    fn reuse_slabs_segregate_small_and_medium_bins() {
        let c = counts();
        let mut pool = ReusePool::<u32>::new(c, false);
        let small = pool.install_new(1, REUSE_HEAP, ALIGN).unwrap();
        let medium = pool.install_new(2, REUSE_HEAP, 512 << 10).unwrap();
        assert_eq!(small.bin, 0);
        assert_eq!(medium.bin, 1);
        assert_eq!(pool.bins[0].len(), 1);
        assert_eq!(pool.bins[1].len(), 1);
        assert_eq!(c.kept.load(Relaxed), 2 * REUSE_HEAP);
    }
}
