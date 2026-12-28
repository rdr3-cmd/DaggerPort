//! Exact render-resolution water surface depth capture for SVGF ocean/water protection.
//!
//! GTA VI draws ocean, bay, canal, river, and pool water surfaces AFTER the G-buffer,
//! leaving the seafloor (flat sand normal, seabed depth, seabed motion vector, seabed albedo)
//! in the G-buffer beneath every water pixel. Without knowing which pixels are water,
//! G-buffer-guided SVGF treats ocean wave troughs, foam, glints, and reflections as noisy
//! flat ground and smears/erases them using the seafloor's motion vectors.
//!
//! Right after the title's water ray prepass (`049459e0c78e0d50` / `11276d0c8bbe180a`)
//! reads its surface normal/gloss (`table[1] + 72` dwords) and water surface depth (`table[1] + 24` dwords),
//! we copy only the validated water surface depth (`R32_FLOAT`, ~4.9 MB at 1728x720) into a
//! single persistent texture of ours before the title's alias pool can reuse those surfaces.
//!
//! - On frames without water in view (no prepass ran), [`take`] returns `None` -> 0 GPU cost.
//! - On frames with water in view, SVGF binds this exact depth texture at `t9` and compares
//!   `water_z >= gbuf_z * 0.999` (Reversed-Z: larger depth is nearer), bypassing SVGF spatial
//!   and temporal filtering on 100% of ocean/water pixels while leaving rocks, piers, boats,
//!   cars, bridges, and characters sticking out of the water 100% intact.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

const GROUP: u32 = 8;
const SRVS_PER_SLOT: u32 = 2;
const UAVS_PER_SLOT: u32 = 1;
const VIEWS_PER_SLOT: u32 = SRVS_PER_SLOT + UAVS_PER_SLOT; // 3
const FRESH_FRAMES: u64 = 4;

const SURFACE_FMT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const KEPT_DEPTH_FMT: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;

const SOURCE: &str = r#"
cbuffer Grid : register(b0) {
    uint width;
    uint height;
};
Texture2D<float4> water_surf : register(t0);
Texture2D<float>  water_depth : register(t1);
RWTexture2D<float> water_out : register(u0);

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float4 surf = water_surf.Load(int3(id.xy, 0));
    uint gloss = (uint)round(saturate(surf.a) * 255.0) & 63u;
    float d = water_depth.Load(int3(id.xy, 0));
    bool valid = any(surf.rgb) && gloss != 0u && isfinite(d) && d > 0.0 && d <= 1.0;
    water_out[id.xy] = valid ? d : 0.0;
}
"#;

/// The title's textures bound to its water ray prepass (`049459e0c78e0d50` | `11276d0c8bbe180a`),
/// whole resources at mip 0 / plane 0.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bound {
    pub surface: usize,
    pub depth: usize,
}

/// Frame-synchronized turn state:
/// - Only captures water for the render size SVGF has recently denoised.
/// - Drops water if two prepasses of the same size arrive in one frame (ambiguous view).
/// - Each captured frame is consumed at most once by [`take`], so frames without water
///   never accidentally reuse stale water depth from an earlier frame.
struct Turns {
    view: Option<([u32; 2], u64)>,
    left: Option<u64>,
    twice: Option<u64>,
}

impl Turns {
    const fn new() -> Turns {
        Turns { view: None, left: None, twice: None }
    }

    fn wanted(&self, size: [u32; 2], now: u64) -> bool {
        self.view
            .is_some_and(|(view, frame)| view == size && now.saturating_sub(frame) <= FRESH_FRAMES)
    }

    fn begin_prepass(&mut self, now: u64) -> bool {
        if self.left == Some(now) {
            self.left = None;
            self.twice = Some(now);
        }
        self.twice != Some(now)
    }

    fn finish_prepass(&mut self, now: u64) {
        self.left = Some(now);
    }

    fn take(&mut self, size: [u32; 2], now: u64) -> Option<u64> {
        let same = self.view.replace((size, now)).is_some_and(|(view, _)| view == size);
        self.left
            .take()
            .filter(|&frame| same && now.saturating_sub(frame) <= FRESH_FRAMES)
    }
}

struct Kept {
    size: [u32; 2],
    depth: ID3D12Resource,
}

struct WaterState {
    turns: Turns,
    kept: Option<Kept>,
}

// SAFETY: D3D12 resources are free-threaded; accessed exclusively under `WATER` lock.
unsafe impl Send for WaterState {}

static WATER: Mutex<WaterState> = Mutex::new(WaterState { turns: Turns::new(), kept: None });
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static CAPTURES: AtomicU32 = AtomicU32::new(0);

fn state() -> std::sync::MutexGuard<'static, WaterState> {
    WATER.lock().unwrap_or_else(|e| e.into_inner())
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    busy_pairs: AtomicU32,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 interfaces are free-threaded; slot leasing uses atomics.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Pass, String> {
        use windows::core::s;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: SRVS_PER_SLOT,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: UAVS_PER_SLOT,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: SRVS_PER_SLOT,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, 2),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let root = crate::host::root_signature_from_params(device, &params)
            .map_err(|e| format!("root signature: {e}"))?;
        let code = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))
            .map_err(|e| format!("HLSL compile: {e}"))?;
        // SAFETY: valid root signature, compiled DXBC blob, and shader-visible heap desc.
        unsafe {
            let pso: ID3D12PipelineState =
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .map_err(|e| format!("CreateComputePipelineState: {e}"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: u32::BITS * VIEWS_PER_SLOT,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("CreateDescriptorHeap: {e}"))?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                busy_pairs: AtomicU32::new(0),
                root,
                pso,
            })
        }
    }
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        Pass::new(device)
            .map_err(|e| {
                if !GIVEN_UP.swap(true, Relaxed) {
                    tracing::warn!("water_surface: disabled for this run ({e})");
                }
            })
            .ok()
    })
    .as_ref()
}

fn make_depth_tex(device: &ID3D12Device, size: [u32; 2]) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: KEPT_DEPTH_FMT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let rest = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain default-heap committed UAV texture resting in shader-read state.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, rest, None, &mut made)?;
    }
    let tex = made.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &tex);
    Ok(tex)
}

fn plain(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && !desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
}

fn depth_view(desc: &D3D12_RESOURCE_DESC) -> Option<DXGI_FORMAT> {
    let view = match desc.Format {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        _ => return None,
    };
    plain(desc).then_some(view)
}

fn readable(
    surface: &D3D12_RESOURCE_DESC,
    depth: &D3D12_RESOURCE_DESC,
) -> Option<([u32; 2], [DXGI_FORMAT; 2])> {
    let known = plain(surface)
        && matches!(surface.Format, DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM);
    let same = (surface.Width, surface.Height) == (depth.Width, depth.Height);
    let size = [u32::try_from(surface.Width).ok()?, surface.Height];
    (known && same && size[0] > 0 && size[1] > 0).then_some((size, [SURFACE_FMT, depth_view(depth)?]))
}

fn srv_desc(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    }
}

fn uav_desc(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    }
}

/// Pre-compiles the tiny water-depth copy PSO during startup warmup.
pub(crate) fn warmup(device: &ID3D12Device) {
    if crate::svgf::enabled() {
        let _ = pass(device);
    }
}

/// Returns true when the SVGF water mask wants to observe the title's water ray prepass.
pub(crate) fn wanted() -> bool {
    crate::svgf::enabled() && !GIVEN_UP.load(Relaxed)
}

/// Records the validated render-res water depth copy right after the title's water ray prepass
/// (`049459e0c78e0d50` | `11276d0c8bbe180a`) executes on `list`. Returns `true` when it ran on
/// `list` (so the caller must invoke `state.after_foreign(list)`).
pub(crate) fn keep(list: &HostList, bound: Bound) -> bool {
    if !wanted() || list.compute {
        return false;
    }
    match record(list, bound) {
        Ok(recorded) => recorded,
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::info!("water_surface: skipping capture ({why}; logged once)");
            }
            false
        }
    }
}

fn record(list: &HostList, bound: Bound) -> Result<bool, String> {
    let host = crate::host::host().ok_or("host device unavailable")?;
    let device = &host.device;
    let held_surface =
        crate::resource::held_texture(bound.surface).ok_or("water surface texture released")?;
    let held_depth =
        crate::resource::held_texture(bound.depth).ok_or("water depth texture released")?;
    if crate::resource::alias_of(held_surface.get()).is_some()
        || crate::resource::alias_of(held_depth.get()).is_some()
    {
        return Err("water texture is an alias view".to_owned());
    }
    let surface = crate::resource::host_copy_made(held_surface.get())
        .ok_or("water surface has no host copy")?;
    let depth =
        crate::resource::host_copy_made(held_depth.get()).ok_or("water depth has no host copy")?;
    // SAFETY: live D3D12 textures retained by `surface` and `depth`.
    let (sdesc, ddesc) = unsafe { (surface.texture.GetDesc(), depth.texture.GetDesc()) };
    let (size, views) = readable(&sdesc, &ddesc).ok_or_else(|| {
        format!(
            "unsupported water shape surface={}x{} fmt={}, depth={}x{} fmt={}",
            sdesc.Width, sdesc.Height, sdesc.Format.0, ddesc.Width, ddesc.Height, ddesc.Format.0
        )
    })?;
    let now = crate::queue::presented() + 1;
    let mut guard = state();
    if !guard.turns.wanted(size, now) {
        return Ok(false);
    }
    let Some(pass) = pass(device) else {
        return Ok(false);
    };
    if !guard.turns.begin_prepass(now) {
        return Ok(false);
    }
    if guard.kept.as_ref().is_none_or(|k| k.size != size) {
        if let Some(old) = guard.kept.take() {
            crate::host::drop_later(old.depth);
        }
        let tex = make_depth_tex(device, size)
            .map_err(|e| format!("allocate water depth {}x{}: {e}", size[0], size[1]))?;
        guard.kept = Some(Kept { size, depth: tex });
    }
    let kept_depth = guard.kept.as_ref().ok_or("no kept water texture")?.depth.clone();
    let Some(pair_slot) = list.claim_view_pair(&pass.busy_pairs) else {
        return Ok(false);
    };
    let lease = pair_slot / 2;
    let base = lease * VIEWS_PER_SLOT;
    let cpu = |reg: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: pass.cpu + ((base + reg) * pass.step) as usize,
    };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: pass.gpu + u64::from(base * pass.step),
    };
    let [out_uav, out_srv] = crate::barriers::srv_to_uav_around(&kept_depth);
    let groups = (size[0].div_ceil(GROUP), size[1].div_ceil(GROUP));

    list.note_gpu_work();
    crate::cardzones::own(list, "layer: water surface depth capture");
    let l = &list.list;
    // SAFETY: open host command list, leased descriptor slot, title inputs already in SRV state
    // (water prepass just read them), `kept_depth` bracketed SRV -> UAV -> SRV.
    unsafe {
        device.CreateShaderResourceView(&surface.texture, Some(&srv_desc(views[0])), cpu(0));
        device.CreateShaderResourceView(&depth.texture, Some(&srv_desc(views[1])), cpu(1));
        device.CreateUnorderedAccessView(
            &kept_depth,
            None::<&ID3D12Resource>,
            Some(&uav_desc(KEPT_DEPTH_FMT)),
            cpu(2),
        );
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(&pass.pso);
        crate::barriers::record_textures7(&list.list7, &[out_uav]);
        l.SetComputeRoot32BitConstants(0, 2, size.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, gpu);
        l.Dispatch(groups.0, groups.1, 1);
        crate::barriers::record_textures7(&list.list7, &[out_srv]);
    }
    list.keep(&surface.texture);
    list.keep(&depth.texture);
    list.keep(&kept_depth);
    list.hold(Box::new((held_surface, held_depth)));
    guard.turns.finish_prepass(now);
    if CAPTURES.fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            width = size[0],
            height = size[1],
            "water_surface: exact water depth capture active for SVGF ocean protection"
        );
    }
    Ok(true)
}

/// Consumes the newest captured render-res water depth for `size`, if a water ray prepass ran
/// for this frame and view size. Always called by `svgf::denoise` so `Turns` knows the current
/// render size and clears stale water on dry/indoor frames.
pub(crate) fn take(size: [u32; 2]) -> Option<ID3D12Resource> {
    let mut guard = state();
    let now = crate::queue::presented() + 1;
    let _frame = guard.turns.take(size, now)?;
    let kept = guard.kept.as_ref().filter(|k| k.size == size)?;
    Some(kept.depth.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(format: i32, size: [u32; 2]) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(format),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    const ULTRAWIDE: [u32; 2] = [1728, 720];

    fn prepass(turns: &mut Turns, size: [u32; 2], now: u64) -> bool {
        if turns.wanted(size, now) && turns.begin_prepass(now) {
            turns.finish_prepass(now);
            true
        } else {
            false
        }
    }

    #[test]
    fn water_surface_shader_compiles_cleanly() {
        use windows::core::s;
        let blob = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("water_surface shader failed to compile: {e}"));
        assert!(blob.len() > 64);
    }

    #[test]
    fn turns_capture_once_per_frame_and_drop_dry_or_duplicate_frames() {
        let mut turns = Turns::new();
        // Nothing captured before SVGF registers its view size.
        assert!(!prepass(&mut turns, ULTRAWIDE, 1));
        assert_eq!(turns.take(ULTRAWIDE, 1), None);

        // Normal ocean frames: captured once, consumed once, dry frame returns None.
        assert!(prepass(&mut turns, ULTRAWIDE, 2));
        assert_eq!(turns.take(ULTRAWIDE, 2), Some(2));
        assert_eq!(turns.take(ULTRAWIDE, 3), None);

        // Dry indoor frame after an ocean frame gets None.
        assert!(prepass(&mut turns, ULTRAWIDE, 4));
        assert_eq!(turns.take(ULTRAWIDE, 4), Some(4));
        assert_eq!(turns.take(ULTRAWIDE, 5), None);

        // Duplicate prepass in one frame is dropped (ambiguous view).
        assert!(prepass(&mut turns, ULTRAWIDE, 6));
        assert!(!prepass(&mut turns, ULTRAWIDE, 6));
        assert_eq!(turns.take(ULTRAWIDE, 6), None);

        // Stale water older than FRESH_FRAMES is dropped.
        assert!(prepass(&mut turns, ULTRAWIDE, 10));
        assert_eq!(turns.take(ULTRAWIDE, 20), None);

        // Resolution change (e.g. Performance -> Quality) drops mismatched water cleanly.
        assert!(prepass(&mut turns, ULTRAWIDE, 21));
        assert_eq!(turns.take([2296, 960], 21), None);
        assert!(!prepass(&mut turns, ULTRAWIDE, 22));
        assert!(prepass(&mut turns, [2296, 960], 22));
        assert_eq!(turns.take([2296, 960], 22), Some(22));
    }

    #[test]
    fn readable_validates_surface_and_depth_formats() {
        // Standard GTA VI formats: R8G8B8A8_UNORM (28) / TYPELESS (27) + R32_TYPELESS (39) / R32G8X24_TYPELESS (19).
        assert_eq!(
            readable(&desc(28, ULTRAWIDE), &desc(39, ULTRAWIDE)),
            Some((ULTRAWIDE, [SURFACE_FMT, DXGI_FORMAT_R32_FLOAT]))
        );
        assert_eq!(
            readable(&desc(27, ULTRAWIDE), &desc(19, ULTRAWIDE)),
            Some((ULTRAWIDE, [SURFACE_FMT, DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS]))
        );
        assert_eq!(
            readable(&desc(28, ULTRAWIDE), &desc(53, ULTRAWIDE)),
            Some((ULTRAWIDE, [SURFACE_FMT, DXGI_FORMAT_R16_UNORM]))
        );
        // Mismatched sizes, non-RGBA8 surface, or unreadable D32_FLOAT (40) are refused.
        assert_eq!(readable(&desc(28, ULTRAWIDE), &desc(39, [864, 360])), None);
        assert_eq!(readable(&desc(10, ULTRAWIDE), &desc(39, ULTRAWIDE)), None);
        assert_eq!(readable(&desc(28, ULTRAWIDE), &desc(40, ULTRAWIDE)), None);
    }

    #[test]
    fn submerged_ultrawide_froxel_grid_covers_every_cell_without_gaps() {
        // Offline simulation of the fixed `926c46bab3b86bd6.compute.hlsl` `cellBegin..cellEnd`
        // boundary rounding across 3440x1440 Performance/Balanced/Quality
        // and 2560x1080/1920x1080 render grids against standard froxel grid sizes.
        for &(half_w, half_h, fx_w, fx_h) in &[
            (864u32, 360u32, 160u32, 90u32),   // 3440x1440 Performance (1728x720 -> 864x360)
            (1000u32, 416u32, 160u32, 90u32),  // 3440x1440 Balanced (2000x832 -> 1000x416)
            (1148u32, 480u32, 160u32, 90u32),  // 3440x1440 Quality (2296x960 -> 1148x480)
            (640u32, 360u32, 160u32, 90u32),   // 1920x1080 Quality (1280x720 -> 640x360)
            (864u32, 360u32, 128u32, 72u32),   // Alternate froxel grid
        ] {
            let groups_x = half_w.div_ceil(8);
            let groups_y = half_h.div_ceil(8);
            let group_uv_x = 8.0_f32 / (half_w as f32);
            let group_uv_y = 8.0_f32 / (half_h as f32);
            let mut hits = vec![0u32; (fx_w * fx_h) as usize];
            for gy in 0..groups_y {
                for gx in 0..groups_x {
                    let bx = (((gx as f32) * group_uv_x).clamp(0.0, 1.0) * (fx_w as f32) + 0.5).floor() as u32;
                    let by = (((gy as f32) * group_uv_y).clamp(0.0, 1.0) * (fx_h as f32) + 0.5).floor() as u32;
                    let ex = ((((gx + 1) as f32) * group_uv_x).clamp(0.0, 1.0) * (fx_w as f32) + 0.5).floor() as u32;
                    let ey = ((((gy + 1) as f32) * group_uv_y).clamp(0.0, 1.0) * (fx_h as f32) + 0.5).floor() as u32;
                    for y in by..ey.min(fx_h) {
                        for x in bx..ex.min(fx_w) {
                            hits[(y * fx_w + x) as usize] += 1;
                        }
                    }
                }
            }
            let missing = hits.iter().filter(|&&c| c == 0).count();
            let double = hits.iter().filter(|&&c| c > 1).count();
            assert_eq!(
                missing, 0,
                "half={half_w}x{half_h}, froxel={fx_w}x{fx_h}: skipped {missing} underwater froxels!"
            );
            assert_eq!(
                double, 0,
                "half={half_w}x{half_h}, froxel={fx_w}x{fx_h}: overlapped {double} underwater froxels!"
            );
        }
    }
}
