//! On-demand F8 GPU X-Ray Pixel & G-Buffer Probe (`logs/probe/probe_<N>_*`).
//!
//! Zero VRAM and zero FPS overhead while idle. When the user presses `F8`,
//! captures a single frame's exact GPU inputs/outputs right around SVGF
//! (`in_hdr`, `after_svgf`, `albedo`, `normals`, `depth`, `mv`) into temporary
//! readback buffers, waits 4 frames for GPU retirement (zero stall), and writes
//! lossless BMPs + a numeric diagnostic `report.txt` on a background thread.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

struct SlotCopy {
    buf: ID3D12Resource,
    row_pitch: u32,
    total_bytes: usize,
    format: DXGI_FORMAT,
}

struct Pending {
    id: u32,
    captured_frame: u64,
    w: u32,
    h: u32,
    mv_scale: [f32; 2],
    albedo_hw_srgb: bool,
    in_hdr: SlotCopy,
    after_svgf: SlotCopy,
    albedo: SlotCopy,
    normals: SlotCopy,
    depth: SlotCopy,
    mv: SlotCopy,
}

// SAFETY: D3D12 readback buffers are free-threaded once GPU copy completes.
unsafe impl Send for Pending {}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static F8_WAS_DOWN: AtomicBool = AtomicBool::new(false);
static CAPTURE_SEQ: AtomicU32 = AtomicU32::new(0);
static BUSY_WRITING: AtomicBool = AtomicBool::new(false);

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(vkey: i32) -> i16;
    fn MessageBeep(u_type: u32) -> i32;
}

fn f8_pressed_edge() -> bool {
    const VK_F8: i32 = 0x77;
    // SAFETY: standard Win32 user32 key state query.
    let down = unsafe { GetAsyncKeyState(VK_F8) } < 0;
    let prev = F8_WAS_DOWN.swap(down, Relaxed);
    down && !prev
}

fn beep_confirm() {
    // SAFETY: standard Win32 user32 non-blocking chime.
    unsafe {
        let _ = MessageBeep(0);
    }
}

fn make_readback(device: &ID3D12Device, src: &ID3D12Resource, view_fmt: DXGI_FORMAT) -> Option<(SlotCopy, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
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

fn record_copy(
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn maybe_capture(
    device: &ID3D12Device,
    list: &crate::host::HostList,
    w: u32,
    h: u32,
    mv_scale: [f32; 2],
    albedo_hw_srgb: bool,
    in_hdr: (&ID3D12Resource, DXGI_FORMAT),
    after_svgf: (&ID3D12Resource, DXGI_FORMAT),
    albedo: (&ID3D12Resource, DXGI_FORMAT),
    normals: (&ID3D12Resource, DXGI_FORMAT),
    depth: (&ID3D12Resource, DXGI_FORMAT),
    mv: (&ID3D12Resource, DXGI_FORMAT),
) {
    let frame = crate::queue::presented();
    // 1) Drain any retired pending capture on a background thread (zero frame stall).
    if let Ok(mut guard) = PENDING.try_lock()
        && guard.as_ref().is_some_and(|p| frame >= p.captured_frame.saturating_add(4))
        && !BUSY_WRITING.swap(true, Relaxed)
        && let Some(p) = guard.take()
    {
        drop(guard);
        let _ = std::thread::Builder::new()
            .name("dagger-pixel-probe".into())
            .spawn(move || {
                write_capture(p);
                BUSY_WRITING.store(false, Relaxed);
            });
    }

    // 2) Trigger a fresh capture only on an F8 press edge when idle.
    if !f8_pressed_edge() {
        return;
    }
    if BUSY_WRITING.load(Relaxed) {
        return;
    }
    let Ok(mut guard) = PENDING.try_lock() else { return };
    if guard.is_some() {
        return;
    }
    let Some((c_in, f_in)) = make_readback(device, in_hdr.0, in_hdr.1) else { return };
    let Some((c_out, f_out)) = make_readback(device, after_svgf.0, after_svgf.1) else { return };
    let Some((c_alb, f_alb)) = make_readback(device, albedo.0, albedo.1) else { return };
    let Some((c_nrm, f_nrm)) = make_readback(device, normals.0, normals.1) else { return };
    let Some((c_dep, f_dep)) = make_readback(device, depth.0, depth.1) else { return };
    let Some((c_mv, f_mv)) = make_readback(device, mv.0, mv.1) else { return };

    record_copy(list, in_hdr.0, &c_in.buf, f_in);
    record_copy(list, after_svgf.0, &c_out.buf, f_out);
    record_copy(list, albedo.0, &c_alb.buf, f_alb);
    record_copy(list, normals.0, &c_nrm.buf, f_nrm);
    record_copy(list, depth.0, &c_dep.buf, f_dep);
    record_copy(list, mv.0, &c_mv.buf, f_mv);

    let id = CAPTURE_SEQ.fetch_add(1, Relaxed) + 1;
    *guard = Some(Pending {
        id,
        captured_frame: frame,
        w,
        h,
        mv_scale,
        albedo_hw_srgb,
        in_hdr: c_in,
        after_svgf: c_out,
        albedo: c_alb,
        normals: c_nrm,
        depth: c_dep,
        mv: c_mv,
    });
    let gb_summary = crate::rr::gbuffer::debug_summary_for([w, h]);
    tracing::info!(id, width = w, height = h, gbuffer = %gb_summary, "pixel_probe: F8 triggered, queued GPU readback");
}

fn probe_dir() -> PathBuf {
    if let Ok(log_file) = std::env::var("DAGGER_LOG")
        && !log_file.trim().is_empty()
        && let Some(dir) = Path::new(log_file.trim()).parent()
        && dir.is_dir()
    {
        return dir.join("probe");
    }
    let cwd_logs = Path::new("logs");
    if cwd_logs.is_dir() {
        return cwd_logs.join("probe");
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            let Some(dir) = cur else { break };
            let candidate = dir.join("logs");
            if candidate.is_dir() {
                return candidate.join("probe");
            }
            cur = dir.parent();
        }
    }
    PathBuf::from("probe")
}

fn map_bytes(slot: &SlotCopy) -> Option<Vec<u8>> {
    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: slot.total_bytes };
    // SAFETY: GPU copy has retired 4 frames ago; mapping for CPU read only.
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
        (1.0 + (mant as f32) / ((1u32 << mant_bits) as f32)) * 2.0f32.powi(exp as i32 - 15)
    }
}

fn read_rgb(bytes: &[u8], pitch: u32, fmt: DXGI_FORMAT, x: u32, y: u32) -> [f32; 3] {
    let row = y as usize * pitch as usize;
    match fmt {
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            let off = row + x as usize * 8;
            if off + 6 > bytes.len() { return [0.0; 3]; }
            let r = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
            let g = u16::from_le_bytes([bytes[off + 2], bytes[off + 3]]);
            let b = u16::from_le_bytes([bytes[off + 4], bytes[off + 5]]);
            [f16_to_f32(r), f16_to_f32(g), f16_to_f32(b)]
        }
        DXGI_FORMAT_R11G11B10_FLOAT => {
            let off = row + x as usize * 4;
            if off + 4 > bytes.len() { return [0.0; 3]; }
            let w = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            [
                decode_uf(w & 0x7FF, 6),
                decode_uf((w >> 11) & 0x7FF, 6),
                decode_uf((w >> 22) & 0x3FF, 5),
            ]
        }
        _ => {
            let off = row + x as usize * 4;
            if off + 4 > bytes.len() { return [0.0; 3]; }
            [bytes[off] as f32 / 255.0, bytes[off + 1] as f32 / 255.0, bytes[off + 2] as f32 / 255.0]
        }
    }
}

fn read_rgba8(bytes: &[u8], pitch: u32, x: u32, y: u32) -> [u8; 4] {
    let off = y as usize * pitch as usize + x as usize * 4;
    if off + 4 > bytes.len() { return [0; 4]; }
    [bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]
}

fn read_depth(bytes: &[u8], pitch: u32, x: u32, y: u32) -> f32 {
    let off = y as usize * pitch as usize + x as usize * 4;
    if off + 4 > bytes.len() { return 0.0; }
    f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn read_mv(bytes: &[u8], pitch: u32, fmt: DXGI_FORMAT, x: u32, y: u32, scale: [f32; 2]) -> [f32; 2] {
    let row = y as usize * pitch as usize;
    match fmt {
        DXGI_FORMAT_R16G16_FLOAT => {
            let off = row + x as usize * 4;
            if off + 4 > bytes.len() { return [0.0; 2]; }
            let a = f16_to_f32(u16::from_le_bytes([bytes[off], bytes[off + 1]]));
            let b = f16_to_f32(u16::from_le_bytes([bytes[off + 2], bytes[off + 3]]));
            [a * scale[0], b * scale[1]]
        }
        DXGI_FORMAT_R32G32_FLOAT => {
            let off = row + x as usize * 8;
            if off + 8 > bytes.len() { return [0.0; 2]; }
            let a = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            let b = f32::from_le_bytes([bytes[off + 4], bytes[off + 5], bytes[off + 6], bytes[off + 7]]);
            [a * scale[0], b * scale[1]]
        }
        _ => [0.0; 2],
    }
}

fn oct24_normal(rgba: [u8; 4]) -> [f32; 3] {
    let p = (rgba[1] as u32) | ((rgba[2] as u32) << 8) | ((rgba[3] as u32) << 16);
    let mut x = (p & 0xFFF) as f32 / 2047.5 - 1.0;
    let mut y = ((p >> 12) & 0xFFF) as f32 / 2047.5 - 1.0;
    let z = 1.0 - x.abs() - y.abs();
    let t = (-z).clamp(0.0, 1.0);
    x -= if x >= 0.0 { t } else { -t };
    y -= if y >= 0.0 { t } else { -t };
    let l = (x * x + y * y + z * z).sqrt();
    if l > 1e-6 { [x / l, y / l, z / l] } else { [0.0, 0.0, 1.0] }
}

#[inline]
fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[inline]
fn srgb_to_lin(u: u8) -> f32 {
    let c = u as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

#[inline]
fn tonemap_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    let m = (v * 1.4) / (1.0 + v * 1.4);
    let s = m.powf(1.0 / 2.2);
    (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn write_bmp(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    let stride = (w as usize * 3).div_ceil(4) * 4;
    let img_bytes = stride * h as usize;
    let file_size = 54 + img_bytes;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(img_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let pad = stride - w as usize * 3;
    for y in 0..h as usize {
        let row = &rgb[y * w as usize * 3..(y + 1) * w as usize * 3];
        for px in row.chunks_exact(3) {
            out.push(px[2]); // B
            out.push(px[1]); // G
            out.push(px[0]); // R
        }
        for _ in 0..pad {
            out.push(0);
        }
    }
    let _ = std::fs::write(path, out);
}

fn write_capture(p: Pending) {
    let Some(b_in) = map_bytes(&p.in_hdr) else { return };
    let Some(b_out) = map_bytes(&p.after_svgf) else { return };
    let Some(b_alb) = map_bytes(&p.albedo) else { return };
    let Some(b_nrm) = map_bytes(&p.normals) else { return };
    let Some(b_dep) = map_bytes(&p.depth) else { return };
    let Some(b_mv) = map_bytes(&p.mv) else { return };

    let dir = probe_dir();
    let _ = std::fs::create_dir_all(&dir);
    let prefix = format!("probe_{:02}", p.id);

    let npix = p.w as usize * p.h as usize;
    let mut img_in = vec![0u8; npix * 3];
    let mut img_out = vec![0u8; npix * 3];
    let mut img_alb = vec![0u8; npix * 3];
    let mut img_nrm = vec![0u8; npix * 3];
    let mut img_dep = vec![0u8; npix * 3];

    let mut top_neon: Vec<(f32, u32, u32)> = Vec::new();
    let mut top_dark: Vec<(f32, u32, u32, u32, u32)> = Vec::new();

    for y in 0..p.h {
        for x in 0..p.w {
            let idx = (y as usize * p.w as usize + x as usize) * 3;
            let ci = read_rgb(&b_in, p.in_hdr.row_pitch, p.in_hdr.format, x, y);
            let co = read_rgb(&b_out, p.after_svgf.row_pitch, p.after_svgf.format, x, y);
            let a8 = read_rgba8(&b_alb, p.albedo.row_pitch, x, y);
            let n8 = read_rgba8(&b_nrm, p.normals.row_pitch, x, y);
            let z = read_depth(&b_dep, p.depth.row_pitch, x, y);

            img_in[idx] = tonemap_u8(ci[0]);
            img_in[idx + 1] = tonemap_u8(ci[1]);
            img_in[idx + 2] = tonemap_u8(ci[2]);

            img_out[idx] = tonemap_u8(co[0]);
            img_out[idx + 1] = tonemap_u8(co[1]);
            img_out[idx + 2] = tonemap_u8(co[2]);

            img_alb[idx] = a8[0];
            img_alb[idx + 1] = a8[1];
            img_alb[idx + 2] = a8[2];

            let nv = oct24_normal(n8);
            img_nrm[idx] = ((nv[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
            img_nrm[idx + 1] = ((nv[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
            img_nrm[idx + 2] = ((nv[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8;

            let zd = ((1.0 + z.max(0.0) * 400.0).log2() / 9.0).clamp(0.0, 1.0);
            let zb = (zd * 255.0) as u8;
            img_dep[idx] = zb;
            img_dep[idx + 1] = zb;
            img_dep[idx + 2] = zb;

            // Collect top saturated/neon pixels in upper 70% of frame (ocean/horizon/islands/lights)
            if y < (p.h * 7 / 10) && x % 2 == 0 && y % 2 == 0 {
                let hi = ci[0].max(ci[1]).max(ci[2]);
                let lo = ci[0].min(ci[1]).min(ci[2]).max(0.0);
                if hi.is_finite() && hi > 0.03 {
                    let sat = (hi - lo) / hi;
                    if sat > 0.65 {
                        let score = sat * hi.min(10.0);
                        if top_neon.len() < 32 || score > top_neon.last().map_or(0.0, |t| t.0) {
                            top_neon.push((score, x, y));
                            top_neon.sort_by(|a, b| b.0.total_cmp(&a.0));
                            top_neon.truncate(32);
                        }
                    }
                }
            }

            // Collect sharpest horizontal dark-dash pixels flanked within +-4px by bright same-depth pixels
            if x >= 4 && x + 4 < p.w && y >= p.h / 8 && y < p.h * 7 / 8 && y % 4 == 0 && z > 1e-4 {
                let yc = luma(co).max(0.0);
                if yc < 0.18 {
                    let mut best_l = None;
                    let mut best_r = None;
                    for d in 1..=4u32 {
                        if best_l.is_none() {
                            let zl = read_depth(&b_dep, p.depth.row_pitch, x - d, y);
                            let yl = luma(read_rgb(&b_out, p.after_svgf.row_pitch, p.after_svgf.format, x - d, y));
                            if (zl - z).abs() / z < 0.09 && yl > (yc * 3.0).max(0.22) {
                                best_l = Some((x - d, yl));
                            }
                        }
                        if best_r.is_none() {
                            let zr = read_depth(&b_dep, p.depth.row_pitch, x + d, y);
                            let yr = luma(read_rgb(&b_out, p.after_svgf.row_pitch, p.after_svgf.format, x + d, y));
                            if (zr - z).abs() / z < 0.09 && yr > (yc * 3.0).max(0.22) {
                                best_r = Some((x + d, yr));
                            }
                        }
                    }
                    if let (Some((lx, yl)), Some((rx, yr))) = (best_l, best_r) {
                        let score = yl.min(yr) / yc.max(0.005);
                        if top_dark.len() < 32 || score > top_dark.last().map_or(0.0, |t| t.0) {
                            top_dark.push((score, x, y, lx, rx));
                            top_dark.sort_by(|a, b| b.0.total_cmp(&a.0));
                            top_dark.truncate(32);
                        }
                    }
                }
            }
        }
    }

    write_bmp(&dir.join(format!("{prefix}_in_hdr.bmp")), p.w, p.h, &img_in);
    write_bmp(&dir.join(format!("{prefix}_after_svgf.bmp")), p.w, p.h, &img_out);
    write_bmp(&dir.join(format!("{prefix}_albedo.bmp")), p.w, p.h, &img_alb);
    write_bmp(&dir.join(format!("{prefix}_normals.bmp")), p.w, p.h, &img_nrm);
    write_bmp(&dir.join(format!("{prefix}_depth.bmp")), p.w, p.h, &img_dep);

    let mut rpt = String::with_capacity(16384);
    let _ = writeln!(rpt, "Dagger GPU X-Ray Pixel Probe #{}", p.id);
    let _ = writeln!(
        rpt,
        "size={}x{} mv_scale=({:.3},{:.3}) albedo_hw_srgb={} formats: in_hdr={} after_svgf={} albedo={} normals={} depth={} mv={}",
        p.w, p.h, p.mv_scale[0], p.mv_scale[1], p.albedo_hw_srgb,
        p.in_hdr.format.0, p.after_svgf.format.0, p.albedo.format.0,
        p.normals.format.0, p.depth.format.0, p.mv.format.0
    );

    let fmt_px = |x: u32, y: u32| -> String {
        let ci = read_rgb(&b_in, p.in_hdr.row_pitch, p.in_hdr.format, x, y);
        let co = read_rgb(&b_out, p.after_svgf.row_pitch, p.after_svgf.format, x, y);
        let a8 = read_rgba8(&b_alb, p.albedo.row_pitch, x, y);
        let alb = [srgb_to_lin(a8[0]), srgb_to_lin(a8[1]), srgb_to_lin(a8[2])];
        let n8 = read_rgba8(&b_nrm, p.normals.row_pitch, x, y);
        let nv = oct24_normal(n8);
        let z = read_depth(&b_dep, p.depth.row_pitch, x, y);
        let mv = read_mv(&b_mv, p.mv.row_pitch, p.mv.format, x, y, p.mv_scale);
        format!(
            "({x:4},{y:4}) z={z:.6} in=({:.3},{:.3},{:.3}) out=({:.3},{:.3},{:.3}) alb8=({:3},{:3},{:3}) albY={:.3} n=({:+.2},{:+.2},{:+.2}) g={:3} mv=({:+.1},{:+.1})",
            ci[0], ci[1], ci[2], co[0], co[1], co[2],
            a8[0], a8[1], a8[2], luma(alb),
            nv[0], nv[1], nv[2], n8[0], mv[0], mv[1]
        )
    };

    let _ = writeln!(rpt, "\n=== CENTER CROSSHAIR SCANLINE (y={}, x={}..{}) ===", p.h / 2, p.w / 2 - 20, p.w / 2 + 20);
    let cy = p.h / 2;
    for x in (p.w / 2 - 20)..=(p.w / 2 + 20) {
        let _ = writeln!(rpt, "  {}", fmt_px(x, cy));
    }

    let _ = writeln!(rpt, "\n=== TOP 32 SATURATED / NEON PIXELS (upper 70% of frame) ===");
    for (score, x, y) in top_neon {
        let _ = writeln!(rpt, "  score={score:6.2} {}", fmt_px(x, y));
    }

    let _ = writeln!(rpt, "\n=== TOP 32 DARK-DASH PIXELS (flanked +-4px by bright same-depth) ===");
    for (score, x, y, lx, rx) in top_dark {
        let _ = writeln!(rpt, "  ratio={score:6.1}x CENTER {}", fmt_px(x, y));
        let _ = writeln!(rpt, "                   LEFT   {}", fmt_px(lx, y));
        let _ = writeln!(rpt, "                   RIGHT  {}", fmt_px(rx, y));
    }

    let rpt_path = dir.join(format!("{prefix}_report.txt"));
    let _ = std::fs::write(&rpt_path, rpt.as_bytes());
    tracing::info!(id = p.id, path = %rpt_path.display(), "pixel_probe: saved X-ray BMPs and numeric report");
    beep_confirm();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_f16_and_r11g11b10() {
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-6);
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-6);
        assert!((f16_to_f32(0x0000)).abs() < 1e-6);
        // R=1.0 (exp=15, mant=0 -> 15<<6=960), G=2.0 (16<<6=1024), B=0.5 (14<<5=448)
        let w = 960u32 | (1024u32 << 11) | (448u32 << 22);
        let bytes = w.to_le_bytes();
        let rgb = read_rgb(&bytes, 4, DXGI_FORMAT_R11G11B10_FLOAT, 0, 0);
        assert!((rgb[0] - 1.0).abs() < 1e-4);
        assert!((rgb[1] - 2.0).abs() < 1e-4);
        assert!((rgb[2] - 0.5).abs() < 1e-4);
    }
}
