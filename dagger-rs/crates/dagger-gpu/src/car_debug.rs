//! On-demand **F6 Car / Wheel / Under-Car Shadow Pipeline X-Ray Debugger**
//! (`logs/car_debug/snap_<NN>/`).
//!
//! Zero VRAM and zero FPS overhead while idle. Press **F6** once while driving
//! behind or alongside vehicles to start a 20-second recording session that
//! automatically captures 5 complete end-to-end GPU snapshots (~4.5 s apart):
//!
//!   1. `01_raw_hdr.bmp`        — Pre-SVGF title linear HDR (render res)
//!   2. `02_after_svgf.bmp`     — Post-SVGF linear HDR (render res)
//!   3. `03_raw_mv.bmp`         — Raw title motion vectors (color-coded direction + speed)
//!   4. `04_stab_mv.bmp`        — Stabilized motion vectors after `wheel_stabilizer`
//!   5. `05_wheel_chaos.bmp`    — `wheel_stabilizer` wheel detection mask + |raw - stab| delta
//!   6. `06_svgf_bias.bmp`      — SVGF silhouette/disocclusion bias mask fed to `sharpen.rs`
//!   7. `07_real_frame.bmp`     — Final real output frame (after DLSS + sharpen + tonemap)
//!   8. `08_fg_raw.bmp`         — Raw FSR 3.1 FG interpolated frame (BEFORE interpolation_guard)
//!   9. `09_fg_guarded.bmp`     — Final FSR 3.1 FG frame (AFTER interpolation_guard)
//!  10. `10_fg_diff.bmp`        — Amplified diff (R = |fg_raw - real|, G = |fg_guarded - fg_raw|)
//!  11. `11_normals_rough.bmp`  — G-buffer world normals (RGB) + roughness/depth diagnostics
//!  12. `report.txt`            — Numeric stage-by-stage noise, blur, MV, wheel-mask & FG report
//!
//! Each snapshot retires asynchronously after 5 frames on a background thread
//! and frees its temporary readback buffers immediately before the next capture.

use std::fmt::Write as _;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SNAPSHOTS_PER_SESSION: u32 = 5;
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(4200);
const RETIRE_FRAMES: u64 = 5;

struct SlotCopy {
    buf: ID3D12Resource,
    row_pitch: u32,
    total_bytes: usize,
    format: DXGI_FORMAT,
}

struct RenderStage {
    w: u32,
    h: u32,
    mv_scale: [f32; 2],
    jitter: [f32; 2],
    albedo_hw_srgb: bool,
    raw_hdr: SlotCopy,
    after_svgf: SlotCopy,
    raw_mv: Option<SlotCopy>,
    stab_mv: SlotCopy,
    wheel_chaos: Option<SlotCopy>,
    svgf_bias: SlotCopy,
    albedo: SlotCopy,
    normals: SlotCopy,
    depth: SlotCopy,
}

struct FgStage {
    w: u32,
    h: u32,
    cam_rot: f32,
    real_frame: SlotCopy,
    fg_raw: SlotCopy,
    fg_guarded: Option<SlotCopy>,
}

struct PendingSnap {
    id: u32,
    captured_frame: u64,
    render: RenderStage,
    fg: Option<FgStage>,
}

// SAFETY: D3D12 readback buffers are free-threaded once GPU copy completes.
unsafe impl Send for PendingSnap {}

struct SessionState {
    remaining: u32,
    next_at: Instant,
    pending: Option<PendingSnap>,
}

static STATE: Mutex<Option<SessionState>> = Mutex::new(None);
static F6_WAS_DOWN: AtomicBool = AtomicBool::new(false);
static SNAP_SEQ: AtomicU32 = AtomicU32::new(0);
static BUSY_WRITING: AtomicBool = AtomicBool::new(false);
static WANT_FG_SNAP: AtomicBool = AtomicBool::new(false);

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(vkey: i32) -> i16;
    fn MessageBeep(u_type: u32) -> i32;
}

fn f6_pressed_edge() -> bool {
    const VK_F6: i32 = 0x75;
    // SAFETY: standard Win32 key state query.
    let down = unsafe { GetAsyncKeyState(VK_F6) } < 0;
    let prev = F6_WAS_DOWN.swap(down, Relaxed);
    down && !prev
}

fn beep(kind: u32) {
    // SAFETY: standard Win32 non-blocking chime.
    unsafe {
        let _ = MessageBeep(kind);
    }
}

fn make_readback(
    device: &ID3D12Device,
    src: &ID3D12Resource,
    view_fmt: DXGI_FORMAT,
) -> Option<(SlotCopy, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    // SAFETY: valid live D3D12 resource.
    let desc = unsafe { src.GetDesc() };
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut num_rows = 0u32;
    let mut row_bytes = 0u64;
    let mut total_bytes = 0u64;
    // SAFETY: querying subresource 0 copy footprint on a valid 2D texture.
    unsafe {
        device.GetCopyableFootprints(
            &desc,
            0,
            1,
            0,
            Some(&mut footprint),
            Some(&mut num_rows),
            Some(&mut row_bytes),
            Some(&mut total_bytes),
        );
    }
    if total_bytes == 0 || footprint.Footprint.RowPitch == 0 {
        return None;
    }
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let buf_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: total_bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut buf: Option<ID3D12Resource> = None;
    // SAFETY: valid readback buffer allocation.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &buf_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buf,
            )
            .ok()?;
    }
    let buf = buf?;
    let slot = SlotCopy {
        buf,
        row_pitch: footprint.Footprint.RowPitch,
        total_bytes: total_bytes as usize,
        format: view_fmt,
    };
    Some((slot, footprint))
}

fn record_copy_enhanced(
    list: &crate::host::HostList,
    src: &ID3D12Resource,
    dst: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let [to_copy, to_srv] = crate::barriers::srv_to_copy_source_around(src);
    // SAFETY: open command list, valid live resources and subresource 0 copy footprint.
    unsafe {
        crate::barriers::record_textures7(&list.list7, &[to_copy]);
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(dst),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(src),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        crate::barriers::record_textures7(&list.list7, &[to_srv]);
    }
    list.keep(dst);
}

fn legacy_transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: D3D12 resource pointer stays live for the barrier call.
                pResource: ManuallyDrop::new(unsafe { std::mem::transmute_copy(res) }),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn record_copy_legacy(
    list: &ID3D12GraphicsCommandList,
    src: &ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
    dst: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    // SAFETY: open FG command list, valid live resources and subresource 0 copy footprint.
    unsafe {
        list.ResourceBarrier(&[legacy_transition(src, state, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(dst),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(src),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        list.ResourceBarrier(&[legacy_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE, state)]);
    }
}

/// Called from `svgf::denoise` once per gameplay frame. Zero-cost when idle.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_render_stage(
    device: &ID3D12Device,
    list: &crate::host::HostList,
    w: u32,
    h: u32,
    mv_scale: [f32; 2],
    jitter: [f32; 2],
    albedo_hw_srgb: bool,
    raw_hdr: (&ID3D12Resource, DXGI_FORMAT),
    after_svgf: (&ID3D12Resource, DXGI_FORMAT),
    raw_mv: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    stab_mv: (&ID3D12Resource, DXGI_FORMAT),
    wheel_chaos: Option<&ID3D12Resource>,
    svgf_bias: &ID3D12Resource,
    albedo: (&ID3D12Resource, DXGI_FORMAT),
    normals: (&ID3D12Resource, DXGI_FORMAT),
    depth: (&ID3D12Resource, DXGI_FORMAT),
) {
    let frame = crate::queue::presented();
    let pressed = f6_pressed_edge();

    let Ok(mut guard) = STATE.try_lock() else { return };

    // 1) Drain any retired pending snapshot on a background thread (zero GPU stall).
    if let Some(sess) = guard.as_mut()
        && sess.pending.as_ref().is_some_and(|p| frame >= p.captured_frame.saturating_add(RETIRE_FRAMES))
        && !BUSY_WRITING.swap(true, Relaxed)
        && let Some(snap) = sess.pending.take()
    {
        WANT_FG_SNAP.store(false, Relaxed);
        let done_session = sess.remaining == 0;
        let _ = std::thread::Builder::new()
            .name("dagger-car-debug".into())
            .spawn(move || {
                write_snapshot(snap, done_session);
                BUSY_WRITING.store(false, Relaxed);
            });
    }

    // 2) Handle F6 toggle (starts 5-snapshot driving session, or cancels an active one).
    if pressed {
        let active = guard.as_ref().is_some_and(|s| s.remaining > 0);
        if active {
            if let Some(s) = guard.as_mut() {
                s.remaining = 0;
            }
            tracing::info!("car_debug: F6 pressed — stopped recording session early");
            beep(0x30);
        } else {
            let pending = guard.take().and_then(|s| s.pending);
            *guard = Some(SessionState {
                remaining: SNAPSHOTS_PER_SESSION,
                next_at: Instant::now(),
                pending,
            });
            tracing::info!(
                snapshots = SNAPSHOTS_PER_SESSION,
                interval_ms = SNAPSHOT_INTERVAL.as_millis() as u64,
                "car_debug: F6 pressed — started 20-second Car/Wheel/Shadow X-Ray session"
            );
            beep(0);
        }
    }

    let Some(sess) = guard.as_mut() else { return };
    if sess.remaining == 0 || sess.pending.is_some() || BUSY_WRITING.load(Relaxed) {
        return;
    }
    if Instant::now() < sess.next_at {
        return;
    }

    // 3) Queue render-stage GPU readbacks for this snapshot.
    let Some((c_raw, f_raw)) = make_readback(device, raw_hdr.0, raw_hdr.1) else { return };
    let Some((c_svgf, f_svgf)) = make_readback(device, after_svgf.0, after_svgf.1) else { return };
    let Some((c_smv, f_smv)) = make_readback(device, stab_mv.0, stab_mv.1) else { return };
    let Some((c_bias, f_bias)) = make_readback(device, svgf_bias, DXGI_FORMAT_R8_UNORM) else { return };
    let Some((c_alb, f_alb)) = make_readback(device, albedo.0, albedo.1) else { return };
    let Some((c_nrm, f_nrm)) = make_readback(device, normals.0, normals.1) else { return };
    let Some((c_dep, f_dep)) = make_readback(device, depth.0, depth.1) else { return };

    let c_rmv = raw_mv.and_then(|(r, fmt)| {
        let (c, f) = make_readback(device, r, fmt)?;
        record_copy_enhanced(list, r, &c.buf, f);
        Some(c)
    });
    let c_wheel = wheel_chaos.and_then(|r| {
        let (c, f) = make_readback(device, r, DXGI_FORMAT_R8_UNORM)?;
        record_copy_enhanced(list, r, &c.buf, f);
        Some(c)
    });

    record_copy_enhanced(list, raw_hdr.0, &c_raw.buf, f_raw);
    record_copy_enhanced(list, after_svgf.0, &c_svgf.buf, f_svgf);
    record_copy_enhanced(list, stab_mv.0, &c_smv.buf, f_smv);
    record_copy_enhanced(list, svgf_bias, &c_bias.buf, f_bias);
    record_copy_enhanced(list, albedo.0, &c_alb.buf, f_alb);
    record_copy_enhanced(list, normals.0, &c_nrm.buf, f_nrm);
    record_copy_enhanced(list, depth.0, &c_dep.buf, f_dep);

    let id = SNAP_SEQ.fetch_add(1, Relaxed) + 1;
    sess.remaining -= 1;
    sess.next_at = Instant::now() + SNAPSHOT_INTERVAL;
    sess.pending = Some(PendingSnap {
        id,
        captured_frame: frame,
        render: RenderStage {
            w,
            h,
            mv_scale,
            jitter,
            albedo_hw_srgb,
            raw_hdr: c_raw,
            after_svgf: c_svgf,
            raw_mv: c_rmv,
            stab_mv: c_smv,
            wheel_chaos: c_wheel,
            svgf_bias: c_bias,
            albedo: c_alb,
            normals: c_nrm,
            depth: c_dep,
        },
        fg: None,
    });
    WANT_FG_SNAP.store(true, Relaxed);
    tracing::info!(id, remaining = sess.remaining, width = w, height = h, "car_debug: queued render-stage snapshot");
}

/// Called from `dlssfg.rs` RIGHT AFTER `feature.context.generate(...)` and BEFORE `interpolation.record(...)`.
pub(crate) fn capture_fg_before(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    f: &crate::fsrfg::Frame<'_>,
    cam_rot: f32,
) {
    if !WANT_FG_SNAP.load(Relaxed) {
        return;
    }
    let Ok(mut guard) = STATE.try_lock() else { return };
    let Some(sess) = guard.as_mut() else { return };
    let Some(pending) = sess.pending.as_mut() else { return };
    if pending.fg.is_some() {
        return;
    }
    let [w, h] = f.size;
    let Some((c_real, f_real)) = make_readback(device, f.picture, f.format) else { return };
    let Some((c_raw, f_raw)) = make_readback(device, f.output, f.format) else { return };

    record_copy_legacy(list, f.picture, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, &c_real.buf, f_real);
    record_copy_legacy(list, f.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, &c_raw.buf, f_raw);

    pending.captured_frame = crate::queue::presented();
    pending.fg = Some(FgStage {
        w,
        h,
        cam_rot,
        real_frame: c_real,
        fg_raw: c_raw,
        fg_guarded: None,
    });
}

/// Called from `dlssfg.rs` RIGHT AFTER `interpolation.record(...)`.
pub(crate) fn capture_fg_after(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    f: &crate::fsrfg::Frame<'_>,
) {
    if !WANT_FG_SNAP.load(Relaxed) {
        return;
    }
    let Ok(mut guard) = STATE.try_lock() else { return };
    let Some(sess) = guard.as_mut() else { return };
    let Some(pending) = sess.pending.as_mut() else { return };
    let Some(fg) = pending.fg.as_mut() else { return };
    if fg.fg_guarded.is_some() {
        return;
    }
    let Some((c_guard, f_guard)) = make_readback(device, f.output, f.format) else { return };
    record_copy_legacy(list, f.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, &c_guard.buf, f_guard);
    fg.fg_guarded = Some(c_guard);
    WANT_FG_SNAP.store(false, Relaxed);
}

fn out_dir() -> PathBuf {
    if let Ok(log_file) = std::env::var("DAGGER_LOG")
        && !log_file.trim().is_empty()
        && let Some(dir) = Path::new(log_file.trim()).parent()
        && dir.is_dir()
    {
        return dir.join("car_debug");
    }
    let cwd_logs = Path::new("logs");
    if cwd_logs.is_dir() {
        return cwd_logs.join("car_debug");
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            let Some(dir) = cur else { break };
            let candidate = dir.join("logs");
            if candidate.is_dir() {
                return candidate.join("car_debug");
            }
            cur = dir.parent();
        }
    }
    PathBuf::from("car_debug")
}

fn map_bytes(slot: &SlotCopy) -> Option<Vec<u8>> {
    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: slot.total_bytes };
    // SAFETY: GPU copy retired RETIRE_FRAMES ago; CPU read-only mapping.
    unsafe {
        slot.buf.Map(0, Some(&range), Some(&mut ptr)).ok()?;
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), slot.total_bytes).to_vec();
        let empty = D3D12_RANGE { Begin: 0, End: 0 };
        slot.buf.Unmap(0, Some(&empty));
        Some(bytes)
    }
}

#[inline]
fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1F) as u32;
    let mant = (h & 0x3FF) as u32;
    if exp == 0 {
        if mant == 0 {
            f32::from_bits(sign)
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3FF;
            f32::from_bits(sign | (e << 23) | (m << 13))
        }
    } else if exp == 31 {
        f32::from_bits(sign | 0x7F80_0000 | (mant << 13))
    } else {
        f32::from_bits(sign | ((exp + (127 - 15)) << 23) | (mant << 13))
    }
}

#[inline]
fn decode_uf(bits: u32, mant_bits: u32) -> f32 {
    let mant_mask = (1u32 << mant_bits) - 1;
    let exp = bits >> mant_bits;
    let mant = bits & mant_mask;
    if exp == 0 {
        (mant as f32) * 2.0f32.powi(-(14 + mant_bits as i32))
    } else if exp == 31 {
        if mant == 0 { f32::INFINITY } else { f32::NAN }
    } else {
        (1.0 + (mant as f32) / ((1u32 << mant_bits) as f32)) * 2.0f32.powi((exp as i32) - 15)
    }
}

fn read_rgb(bytes: &[u8], pitch: usize, fmt: DXGI_FORMAT, x: usize, y: usize) -> [f32; 3] {
    match fmt {
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            let off = y * pitch + x * 8;
            if off + 8 > bytes.len() { return [0.0; 3]; }
            [
                f16_to_f32(u16::from_le_bytes([bytes[off], bytes[off + 1]])),
                f16_to_f32(u16::from_le_bytes([bytes[off + 2], bytes[off + 3]])),
                f16_to_f32(u16::from_le_bytes([bytes[off + 4], bytes[off + 5]])),
            ]
        }
        DXGI_FORMAT_R11G11B10_FLOAT => {
            let off = y * pitch + x * 4;
            if off + 4 > bytes.len() { return [0.0; 3]; }
            let u = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            [decode_uf(u & 0x7FF, 6), decode_uf((u >> 11) & 0x7FF, 6), decode_uf((u >> 22) & 0x3FF, 5)]
        }
        _ => {
            let off = y * pitch + x * 4;
            if off + 4 > bytes.len() { return [0.0; 3]; }
            [bytes[off] as f32 / 255.0, bytes[off + 1] as f32 / 255.0, bytes[off + 2] as f32 / 255.0]
        }
    }
}

fn read_rgba8(bytes: &[u8], pitch: usize, x: usize, y: usize) -> [u8; 4] {
    let off = y * pitch + x * 4;
    if off + 4 > bytes.len() { return [0; 4]; }
    [bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]
}

fn read_r8(bytes: &[u8], pitch: usize, x: usize, y: usize) -> u8 {
    let off = y * pitch + x;
    if off >= bytes.len() { 0 } else { bytes[off] }
}

fn read_depth(bytes: &[u8], pitch: usize, fmt: DXGI_FORMAT, x: usize, y: usize) -> f32 {
    match fmt {
        DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_TYPELESS => {
            let off = y * pitch + x * 4;
            if off + 4 > bytes.len() { return 0.0; }
            f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        }
        DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS | DXGI_FORMAT_R32G8X24_TYPELESS => {
            let off = y * pitch + x * 8;
            if off + 4 > bytes.len() { return 0.0; }
            f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        }
        DXGI_FORMAT_R24_UNORM_X8_TYPELESS | DXGI_FORMAT_R24G8_TYPELESS => {
            let off = y * pitch + x * 4;
            if off + 4 > bytes.len() { return 0.0; }
            let u = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            ((u & 0x00FF_FFFF) as f32) / 16777215.0
        }
        DXGI_FORMAT_R16_UNORM | DXGI_FORMAT_R16_TYPELESS => {
            let off = y * pitch + x * 2;
            if off + 2 > bytes.len() { return 0.0; }
            u16::from_le_bytes([bytes[off], bytes[off + 1]]) as f32 / 65535.0
        }
        _ => 0.0,
    }
}

fn read_mv_px(bytes: &[u8], pitch: usize, fmt: DXGI_FORMAT, scale: [f32; 2], x: usize, y: usize) -> [f32; 2] {
    let raw = match fmt {
        DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS => {
            let off = y * pitch + x * 4;
            if off + 4 > bytes.len() { return [0.0; 2]; }
            [
                f16_to_f32(u16::from_le_bytes([bytes[off], bytes[off + 1]])),
                f16_to_f32(u16::from_le_bytes([bytes[off + 2], bytes[off + 3]])),
            ]
        }
        DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R32G32_TYPELESS => {
            let off = y * pitch + x * 8;
            if off + 8 > bytes.len() { return [0.0; 2]; }
            [
                f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]),
                f32::from_le_bytes([bytes[off + 4], bytes[off + 5], bytes[off + 6], bytes[off + 7]]),
            ]
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            let off = y * pitch + x * 8;
            if off + 4 > bytes.len() { return [0.0; 2]; }
            [
                f16_to_f32(u16::from_le_bytes([bytes[off], bytes[off + 1]])),
                f16_to_f32(u16::from_le_bytes([bytes[off + 2], bytes[off + 3]])),
            ]
        }
        DXGI_FORMAT_R16G16_SNORM => {
            let off = y * pitch + x * 4;
            if off + 4 > bytes.len() { return [0.0; 2]; }
            [
                (i16::from_le_bytes([bytes[off], bytes[off + 1]]) as f32 / 32767.0).clamp(-1.0, 1.0),
                (i16::from_le_bytes([bytes[off + 2], bytes[off + 3]]) as f32 / 32767.0).clamp(-1.0, 1.0),
            ]
        }
        _ => [0.0; 2],
    };
    let sx = if scale[0] == 0.0 { 1.0 } else { scale[0] };
    let sy = if scale[1] == 0.0 { 1.0 } else { scale[1] };
    [raw[0] * sx, raw[1] * sy]
}

fn oct24_normal(gba: [u8; 3]) -> [f32; 3] {
    let p = (gba[0] as u32) | ((gba[1] as u32) << 8) | ((gba[2] as u32) << 16);
    let mut x = ((p & 0xFFF) as f32) * (1.0 / 2047.5) - 1.0;
    let mut y = (((p >> 12) & 0xFFF) as f32) * (1.0 / 2047.5) - 1.0;
    let z = 1.0 - x.abs() - y.abs();
    let t = (-z).clamp(0.0, 1.0);
    x -= if x >= 0.0 { t } else { -t };
    y -= if y >= 0.0 { t } else { -t };
    let len = (x * x + y * y + z * z).sqrt().max(1e-6);
    [x / len, y / len, z / len]
}

#[inline]
fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[inline]
fn tonemap_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    let m = v / (1.0 + v);
    (m.powf(1.0 / 2.2).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Encodes a 2D motion vector (in render pixels) into intuitive RGB:
/// R = horizontal (+/- around 128), G = vertical (+/- around 128), B = speed magnitude!
fn mv_to_rgb(v: [f32; 2]) -> [u8; 3] {
    if !v[0].is_finite() || !v[1].is_finite() {
        return [255, 0, 255];
    }
    let speed = (v[0] * v[0] + v[1] * v[1]).sqrt();
    let r = ((v[0] / 32.0).clamp(-1.0, 1.0) * 127.0 + 128.0) as u8;
    let g = ((v[1] / 32.0).clamp(-1.0, 1.0) * 127.0 + 128.0) as u8;
    let b = ((speed / 24.0).clamp(0.0, 1.0) * 255.0) as u8;
    [r, g, b]
}

fn write_bmp_rgb(path: &Path, w: usize, h: usize, rgb: &[u8]) {
    let row_stride = (w * 3 + 3) & !3;
    let img_bytes = row_stride * h;
    let file_bytes = 54 + img_bytes;
    let mut out = vec![0u8; file_bytes];
    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&(file_bytes as u32).to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&(w as i32).to_le_bytes());
    out[22..26].copy_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&24u16.to_le_bytes());
    out[34..38].copy_from_slice(&(img_bytes as u32).to_le_bytes());
    for y in 0..h {
        let dst = &mut out[54 + y * row_stride..54 + y * row_stride + w * 3];
        let src = &rgb[y * w * 3..(y + 1) * w * 3];
        for x in 0..w {
            dst[x * 3] = src[x * 3 + 2];
            dst[x * 3 + 1] = src[x * 3 + 1];
            dst[x * 3 + 2] = src[x * 3];
        }
    }
    let _ = std::fs::write(path, out);
}

fn write_snapshot(snap: PendingSnap, done_session: bool) {
    let dir = out_dir().join(format!("snap_{:02}", snap.id));
    let _ = std::fs::create_dir_all(&dir);

    let r = &snap.render;
    let (rw, rh) = (r.w as usize, r.h as usize);
    let Some(b_raw) = map_bytes(&r.raw_hdr) else { return };
    let Some(b_svgf) = map_bytes(&r.after_svgf) else { return };
    let Some(b_smv) = map_bytes(&r.stab_mv) else { return };
    let Some(b_bias) = map_bytes(&r.svgf_bias) else { return };
    let Some(b_nrm) = map_bytes(&r.normals) else { return };
    let Some(b_dep) = map_bytes(&r.depth) else { return };
    let Some(b_alb) = map_bytes(&r.albedo) else { return };
    let b_rmv = r.raw_mv.as_ref().and_then(map_bytes);
    let b_wheel = r.wheel_chaos.as_ref().and_then(map_bytes);

    let mut img_raw = vec![0u8; rw * rh * 3];
    let mut img_svgf = vec![0u8; rw * rh * 3];
    let mut img_rmv = vec![0u8; rw * rh * 3];
    let mut img_smv = vec![0u8; rw * rh * 3];
    let mut img_wheel = vec![0u8; rw * rh * 3];
    let mut img_bias = vec![0u8; rw * rh * 3];
    let mut img_nrm = vec![0u8; rw * rh * 3];
    let mut img_alb = vec![0u8; rw * rh * 3];

    // ROI: lower-center road + player car + wheels + under-car shadow (x=20..80%, y=45..95%)
    let (rx0, rx1) = (rw * 20 / 100, rw * 80 / 100);
    let (ry0, ry1) = (rh * 45 / 100, rh * 95 / 100);

    let mut roi_px = 0u64;
    let mut wheel_gt12 = 0u64;
    let mut wheel_gt50 = 0u64;
    let mut mv_changed_px = 0u64;
    let mut mv_delta_sum = 0.0f64;
    let mut mv_delta_max = 0.0f32;
    let mut bias_gt10 = 0u64;
    let mut ground_px = 0u64;
    let mut ground_raw_lap = 0.0f64;
    let mut ground_svgf_lap = 0.0f64;
    let mut ground_mv_sum = 0.0f64;
    let mut ground_mv_max = 0.0f32;
    let mut wheel_raw_lap = 0.0f64;
    let mut wheel_svgf_lap = 0.0f64;

    // Precompute luma arrays for fast 2D spatial noise (Laplacian / high-freq energy) measurement.
    let mut y_raw = vec![0.0f32; rw * rh];
    let mut y_svgf = vec![0.0f32; rw * rh];

    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            let o3 = idx * 3;
            let c_raw = read_rgb(&b_raw, r.raw_hdr.row_pitch as usize, r.raw_hdr.format, x, y);
            let c_svgf = read_rgb(&b_svgf, r.after_svgf.row_pitch as usize, r.after_svgf.format, x, y);
            y_raw[idx] = luma(c_raw);
            y_svgf[idx] = luma(c_svgf);
            img_raw[o3] = tonemap_u8(c_raw[0]);
            img_raw[o3 + 1] = tonemap_u8(c_raw[1]);
            img_raw[o3 + 2] = tonemap_u8(c_raw[2]);
            img_svgf[o3] = tonemap_u8(c_svgf[0]);
            img_svgf[o3 + 1] = tonemap_u8(c_svgf[1]);
            img_svgf[o3 + 2] = tonemap_u8(c_svgf[2]);

            let smv = read_mv_px(&b_smv, r.stab_mv.row_pitch as usize, r.stab_mv.format, r.mv_scale, x, y);
            let smv_c = mv_to_rgb(smv);
            img_smv[o3..o3 + 3].copy_from_slice(&smv_c);

            let rmv = match (&b_rmv, &r.raw_mv) {
                (Some(bytes), Some(slot)) => read_mv_px(bytes, slot.row_pitch as usize, slot.format, r.mv_scale, x, y),
                _ => smv,
            };
            let rmv_c = mv_to_rgb(rmv);
            img_rmv[o3..o3 + 3].copy_from_slice(&rmv_c);

            let wv = match (&b_wheel, &r.wheel_chaos) {
                (Some(bytes), Some(slot)) => read_r8(bytes, slot.row_pitch as usize, x, y),
                _ => 0,
            };
            let dmv = ((rmv[0] - smv[0]).powi(2) + (rmv[1] - smv[1]).powi(2)).sqrt();
            // Wheel chaos visualization: R = chaos mask, G = stabilized MV delta (8x), B = tonemapped scene dim
            img_wheel[o3] = wv;
            img_wheel[o3 + 1] = (dmv * 12.0).clamp(0.0, 255.0) as u8;
            img_wheel[o3 + 2] = (img_svgf[o3] / 3).min(80);

            let bv = read_r8(&b_bias, r.svgf_bias.row_pitch as usize, x, y);
            img_bias[o3] = bv;
            img_bias[o3 + 1] = (bv as u16 * 3 / 4) as u8;
            img_bias[o3 + 2] = img_svgf[o3] / 3;

            let nt = read_rgba8(&b_nrm, r.normals.row_pitch as usize, x, y);
            let n = oct24_normal([nt[1], nt[2], nt[3]]);
            img_nrm[o3] = ((n[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
            img_nrm[o3 + 1] = ((n[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
            img_nrm[o3 + 2] = ((n[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8;

            let a8 = read_rgba8(&b_alb, r.albedo.row_pitch as usize, x, y);
            img_alb[o3] = a8[0];
            img_alb[o3 + 1] = a8[1];
            img_alb[o3 + 2] = a8[2];

            if x >= rx0 && x < rx1 && y >= ry0 && y < ry1 {
                roi_px += 1;
                if wv >= 31 { wheel_gt12 += 1; }
                if wv >= 128 { wheel_gt50 += 1; }
                if dmv > 0.25 {
                    mv_changed_px += 1;
                    mv_delta_sum += dmv as f64;
                    mv_delta_max = mv_delta_max.max(dmv);
                }
                if bv >= 26 { bias_gt10 += 1; }
            }
        }
    }

    // Measure high-frequency spatial noise on flat under-car ground & detected wheel pixels.
    for y in (ry0.max(1))..(ry1.min(rh - 1)) {
        for x in (rx0.max(1))..(rx1.min(rw - 1)) {
            let idx = y * rw + x;
            let z = read_depth(&b_dep, r.depth.row_pitch as usize, r.depth.format, x, y);
            if !(z > 0.001 && z <= 1.0) { continue; }
            let nt = read_rgba8(&b_nrm, r.normals.row_pitch as usize, x, y);
            let rough = 1.0 - (nt[0] as f32 / 255.0);
            let n = oct24_normal([nt[1], nt[2], nt[3]]);
            let wv = match (&b_wheel, &r.wheel_chaos) {
                (Some(bytes), Some(slot)) => read_r8(bytes, slot.row_pitch as usize, x, y),
                _ => 0,
            };
            let lap_r = (y_raw[idx] - 0.25 * (y_raw[idx - 1] + y_raw[idx + 1] + y_raw[idx - rw] + y_raw[idx + rw])).abs()
                / (y_raw[idx] + 0.02);
            let lap_s = (y_svgf[idx] - 0.25 * (y_svgf[idx - 1] + y_svgf[idx + 1] + y_svgf[idx - rw] + y_svgf[idx + rw])).abs()
                / (y_svgf[idx] + 0.02);
            if n[2] > 0.84 && rough > 0.35 && wv < 31 {
                ground_px += 1;
                ground_raw_lap += lap_r as f64;
                ground_svgf_lap += lap_s as f64;
                let smv = read_mv_px(&b_smv, r.stab_mv.row_pitch as usize, r.stab_mv.format, r.mv_scale, x, y);
                let spd = (smv[0] * smv[0] + smv[1] * smv[1]).sqrt();
                ground_mv_sum += spd as f64;
                ground_mv_max = ground_mv_max.max(spd);
            } else if wv >= 31 {
                wheel_raw_lap += lap_r as f64;
                wheel_svgf_lap += lap_s as f64;
            }
        }
    }

    write_bmp_rgb(&dir.join("01_raw_hdr.bmp"), rw, rh, &img_raw);
    write_bmp_rgb(&dir.join("02_after_svgf.bmp"), rw, rh, &img_svgf);
    write_bmp_rgb(&dir.join("03_raw_mv.bmp"), rw, rh, &img_rmv);
    write_bmp_rgb(&dir.join("04_stab_mv.bmp"), rw, rh, &img_smv);
    write_bmp_rgb(&dir.join("05_wheel_chaos.bmp"), rw, rh, &img_wheel);
    write_bmp_rgb(&dir.join("06_svgf_bias.bmp"), rw, rh, &img_bias);
    write_bmp_rgb(&dir.join("11_normals_rough.bmp"), rw, rh, &img_nrm);
    write_bmp_rgb(&dir.join("12_albedo.bmp"), rw, rh, &img_alb);

    let mut rpt = String::with_capacity(4096);
    let _ = writeln!(rpt, "=== DAGGER CAR / WHEEL / SHADOW PIPELINE X-RAY (snap_{:02}) ===", snap.id);
    let _ = writeln!(rpt, "render={}x{} mv_scale={:?} jitter={:?} albedo_hw_srgb={}", rw, rh, r.mv_scale, r.jitter, r.albedo_hw_srgb);
    let _ = writeln!(
        rpt,
        "ROI (x=20..80%, y=45..95%, {} px): wheel_chaos>0.12={} ({:.2}%) wheel_chaos>0.50={} ({:.2}%) mv_modified_px={} (avg_delta={:.2}px max_delta={:.2}px) svgf_bias>0.10={} ({:.2}%)",
        roi_px,
        wheel_gt12,
        100.0 * wheel_gt12 as f64 / roi_px.max(1) as f64,
        wheel_gt50,
        100.0 * wheel_gt50 as f64 / roi_px.max(1) as f64,
        mv_changed_px,
        if mv_changed_px > 0 { mv_delta_sum / mv_changed_px as f64 } else { 0.0 },
        mv_delta_max,
        bias_gt10,
        100.0 * bias_gt10 as f64 / roi_px.max(1) as f64,
    );
    let _ = writeln!(
        rpt,
        "FLAT_GROUND ({} px): avg_mv={:.2}px max_mv={:.2}px | rel_noise RAW_HDR={:.4} -> AFTER_SVGF={:.4} (reduction={:.1}%)",
        ground_px,
        if ground_px > 0 { ground_mv_sum / ground_px as f64 } else { 0.0 },
        ground_mv_max,
        if ground_px > 0 { ground_raw_lap / ground_px as f64 } else { 0.0 },
        if ground_px > 0 { ground_svgf_lap / ground_px as f64 } else { 0.0 },
        if ground_raw_lap > 1e-6 { 100.0 * (1.0 - ground_svgf_lap / ground_raw_lap) } else { 0.0 },
    );
    let _ = writeln!(
        rpt,
        "DETECTED_WHEELS ({} px): rel_noise RAW_HDR={:.4} -> AFTER_SVGF={:.4}",
        wheel_gt12,
        if wheel_gt12 > 0 { wheel_raw_lap / wheel_gt12 as f64 } else { 0.0 },
        if wheel_gt12 > 0 { wheel_svgf_lap / wheel_gt12 as f64 } else { 0.0 },
    );

    // Output / FSR 3.1 FG stage (3440x1440)
    if let Some(fg) = &snap.fg {
        let (ow, oh) = (fg.w as usize, fg.h as usize);
        if let (Some(b_real), Some(b_fgraw)) = (map_bytes(&fg.real_frame), map_bytes(&fg.fg_raw)) {
            let b_fgg = fg.fg_guarded.as_ref().and_then(map_bytes);
            let mut img_real = vec![0u8; ow * oh * 3];
            let mut img_fgraw = vec![0u8; ow * oh * 3];
            let mut img_fgg = vec![0u8; ow * oh * 3];
            let mut img_diff = vec![0u8; ow * oh * 3];

            let (ox0, ox1) = (ow * 20 / 100, ow * 80 / 100);
            let (oy0, oy1) = (oh * 45 / 100, oh * 95 / 100);
            let mut roi_out_px = 0u64;
            let mut diff_raw_real_sum = 0.0f64;
            let mut diff_guard_raw_sum = 0.0f64;
            let mut guard_touched_px = 0u64;

            for y in 0..oh {
                for x in 0..ow {
                    let o3 = (y * ow + x) * 3;
                    let pr = read_rgba8(&b_real, fg.real_frame.row_pitch as usize, x, y);
                    let pf = read_rgba8(&b_fgraw, fg.fg_raw.row_pitch as usize, x, y);
                    let pg = match (&b_fgg, &fg.fg_guarded) {
                        (Some(b), Some(s)) => read_rgba8(b, s.row_pitch as usize, x, y),
                        _ => pf,
                    };
                    img_real[o3] = pr[0];
                    img_real[o3 + 1] = pr[1];
                    img_real[o3 + 2] = pr[2];
                    img_fgraw[o3] = pf[0];
                    img_fgraw[o3 + 1] = pf[1];
                    img_fgraw[o3 + 2] = pf[2];
                    img_fgg[o3] = pg[0];
                    img_fgg[o3 + 1] = pg[1];
                    img_fgg[o3 + 2] = pg[2];

                    let drr = ((pf[0] as i32 - pr[0] as i32).abs()
                        + (pf[1] as i32 - pr[1] as i32).abs()
                        + (pf[2] as i32 - pr[2] as i32).abs()) as f32 / 3.0;
                    let dgr = ((pg[0] as i32 - pf[0] as i32).abs()
                        + (pg[1] as i32 - pf[1] as i32).abs()
                        + (pg[2] as i32 - pf[2] as i32).abs()) as f32 / 3.0;
                    img_diff[o3] = (drr * 6.0).clamp(0.0, 255.0) as u8;
                    img_diff[o3 + 1] = (dgr * 8.0).clamp(0.0, 255.0) as u8;
                    img_diff[o3 + 2] = pr[2] / 4;

                    if x >= ox0 && x < ox1 && y >= oy0 && y < oy1 {
                        roi_out_px += 1;
                        diff_raw_real_sum += drr as f64;
                        diff_guard_raw_sum += dgr as f64;
                        if dgr > 1.5 {
                            guard_touched_px += 1;
                        }
                    }
                }
            }

            write_bmp_rgb(&dir.join("07_real_frame.bmp"), ow, oh, &img_real);
            write_bmp_rgb(&dir.join("08_fg_raw.bmp"), ow, oh, &img_fgraw);
            write_bmp_rgb(&dir.join("09_fg_guarded.bmp"), ow, oh, &img_fgg);
            write_bmp_rgb(&dir.join("10_fg_diff.bmp"), ow, oh, &img_diff);

            let _ = writeln!(
                rpt,
                "FSR_FG ({}x{}, cam_rot={:.4}): ROI |fg_raw - real|={:.2}/255 | |fg_guarded - fg_raw|={:.2}/255 | guard_touched={} ({:.2}%)",
                ow,
                oh,
                fg.cam_rot,
                diff_raw_real_sum / roi_out_px.max(1) as f64,
                diff_guard_raw_sum / roi_out_px.max(1) as f64,
                guard_touched_px,
                100.0 * guard_touched_px as f64 / roi_out_px.max(1) as f64,
            );
        }
    } else {
        let _ = writeln!(rpt, "FSR_FG: inactive or skipped on this frame");
    }

    let rpt_path = dir.join("report.txt");
    let _ = std::fs::write(&rpt_path, &rpt);
    tracing::info!(id = snap.id, path = %rpt_path.display(), "car_debug: saved full pipeline X-ray snapshot");
    if done_session {
        beep(0x40);
        std::thread::sleep(Duration::from_millis(180));
        beep(0x40);
    } else {
        beep(0);
    }
}
