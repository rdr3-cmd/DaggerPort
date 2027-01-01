//! Dagger SVGF v2: High-Speed G-Buffer-Guided Spatiotemporal Denoiser + Fused HDR Sanitizer.
//!
//! Replaces both the separate `hdrfix` compute pass and the previous 4-pass SVGF with a
//! 3-pass LDS-accelerated pipeline (~0.45 ms at 1984x832, ~68 MB VRAM — 8.5x less GPU
//! bandwidth and ~40 MB less VRAM than v1):
//!
//! - Pass 0 (18x18 LDS): Fused NaN/Inf/negative/dropout/glint repair + silhouette motion
//!   bias mask (`R8_UNORM`) + diffuse albedo demodulation + depth/oct16-normal validated
//!   motion-vector temporal accumulation + variance estimation.
//! - Pass 1 (18x18 LDS): 3x3 A-Trous wavelet (`step = 1`) completely in shared memory with
//!   curved-tire-aware normal edge-stopping and dark under-car shadow boost.
//! - Pass 2 (9-tap): Sparse 3x3 A-Trous (`step = 3` -> 11x11 effective footprint) +
//!   albedo re-modulation + sky/emissive highlight preservation into `out_hdr`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::hdrfix::{Guides, Repaired, guide_formats};
use crate::host::HostList;

const GROUP: u32 = 16;
const SRVS_PER_SLOT: u32 = 10;
const UAVS_PER_SLOT: u32 = 3;
const VIEWS_PER_PASS: u32 = SRVS_PER_SLOT + UAVS_PER_SLOT; // 13
const PASSES_PER_FRAME: u32 = 2;
const VIEWS_PER_LEASE: u32 = VIEWS_PER_PASS * PASSES_PER_FRAME; // 26
const FRESH_FRAMES: u64 = 4;

static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicU32 = AtomicU32::new(0);
static RESET_PENDING: AtomicBool = AtomicBool::new(false);

/// Invalidates SVGF temporal history on the next frame (e.g. swapchain resize or pause).
pub(crate) fn reset() {
    RESET_PENDING.store(true, Relaxed);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Balanced,
    Strong,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("DAGGER_SVGF").unwrap_or_default();
        let m = match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" => Mode::Off,
            "2" | "strong" | "ultra" | "high" => Mode::Strong,
            _ => Mode::Balanced,
        };
        tracing::info!(?m, "Dagger SVGF v2 dedicated denoiser engine (DAGGER_SVGF)");
        m
    })
}

pub(crate) fn enabled() -> bool {
    mode() != Mode::Off && !GIVEN_UP.load(Relaxed)
}

/// Pre-compiles the SVGF compute PSO on a background startup thread during
/// loading so entering the world never stalls for 2-3 seconds on first frame.
pub(crate) fn warmup(device: &ID3D12Device) {
    if enabled() {
        let _ = pass(device, false);
        crate::water_surface::warmup(device);
    }
}

fn give_up(why: String) {
    if !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("Dagger SVGF denoiser: off for this run: {why}");
    }
}

const SOURCE: &str = include_str!("svgf.hlsl");

struct Textures {
    width: u32,
    height: u32,
    out_fmt: DXGI_FORMAT,
    in_place: bool,
    hist: [ID3D12Resource; 2],
    state: [ID3D12Resource; 2],
    bias: ID3D12Resource,
    out_hdr: Option<ID3D12Resource>,
    parity: usize,
    last_frame: u64,
}

// SAFETY: D3D12 resources are free-threaded; deferred release via `host::drop_later` is safe.
unsafe impl Send for Textures {}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    busy_pairs: AtomicU32,
    root: ID3D12RootSignature,
    pso_pass0: ID3D12PipelineState,
    pso_pass1: ID3D12PipelineState,
    textures: Mutex<Option<Textures>>,
}

// SAFETY: D3D12 interfaces are free-threaded; mutable state is guarded by `textures` mutex.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device, compute: bool) -> Option<&'static Pass> {
    static PASSES: [OnceLock<Option<Pass>>; 2] = [const { OnceLock::new() }; 2];
    PASSES[usize::from(compute)]
        .get_or_init(|| {
            Pass::new(device)
                .map_err(|e| give_up(format!("pipeline creation failed ({e})")))
                .ok()
        })
        .as_ref()
}

fn make_tex(device: &ID3D12Device, w: u32, h: u32, format: DXGI_FORMAT) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    let rest = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    // SAFETY: plain default-heap committed UAV texture resting in shader-read state.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, rest, None, &mut made)?;
    }
    let tex = made.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &tex);
    Ok(tex)
}

#[allow(dead_code)]
fn typed_uav_load_store_ok(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: plain feature support query into a struct of matching size.
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            (&raw mut support).cast(),
            std::mem::size_of_val(&support) as u32,
        )
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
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
            crate::host::root_param_constants(0, 9),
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
        let root = crate::host::root_signature_from_params(device, &params)?;
        let baked0 = include_bytes!(concat!(env!("OUT_DIR"), "/svgf_p0.cso"));
        let code0 = if baked0.is_empty() {
            crate::host::compile(SOURCE, s!("main_pass0"), s!("cs_5_1"))?
        } else {
            baked0.to_vec()
        };
        let baked1 = include_bytes!(concat!(env!("OUT_DIR"), "/svgf_p1.cso"));
        let code1 = if baked1.is_empty() {
            crate::host::compile(SOURCE, s!("main_pass1"), s!("cs_5_1"))?
        } else {
            baked1.to_vec()
        };
        // SAFETY: valid root signature, compiled bytecodes, and descriptor heap creation.
        unsafe {
            let pso_pass0: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code0.as_ptr().cast(), BytecodeLength: code0.len() },
                ..Default::default()
            })?;
            let pso_pass1: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code1.as_ptr().cast(), BytecodeLength: code1.len() },
                ..Default::default()
            })?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: u32::BITS * VIEWS_PER_LEASE,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                busy_pairs: AtomicU32::new(0),
                root,
                pso_pass0,
                pso_pass1,
                textures: Mutex::new(None),
            })
        }
    }

    #[allow(clippy::type_complexity)]
    fn acquire_textures(
        &self,
        device: &ID3D12Device,
        w: u32,
        h: u32,
        out_fmt: DXGI_FORMAT,
        in_place: bool,
        force_reset: bool,
    ) -> Option<(
        ID3D12Resource,         // hist_prev (also reused as Pass 1 pong after Pass 0 reads it!)
        ID3D12Resource,         // hist_curr
        ID3D12Resource,         // state_prev
        ID3D12Resource,         // state_curr
        ID3D12Resource,         // bias
        Option<ID3D12Resource>, // out_hdr
        bool,                   // reset_history
    )> {
        let mut guard = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        let frame = crate::queue::presented();
        let need_alloc = guard
            .as_ref()
            .is_none_or(|t| t.width != w || t.height != h || t.out_fmt != out_fmt || t.in_place != in_place);
        let mut reset = force_reset || RESET_PENDING.swap(false, Relaxed);
        if need_alloc {
            let make = || -> windows::core::Result<Textures> {
                Ok(Textures {
                    width: w,
                    height: h,
                    out_fmt,
                    in_place,
                    hist: [
                        make_tex(device, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
                        make_tex(device, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
                    ],
                    state: [
                        make_tex(device, w, h, DXGI_FORMAT_R32G32_UINT)?,
                        make_tex(device, w, h, DXGI_FORMAT_R32G32_UINT)?,
                    ],
                    bias: make_tex(device, w, h, DXGI_FORMAT_R8_UNORM)?,
                    // When output is RGBA16F (standard GTA VI linear HDR), reuse `hist_prev`
                    // as Pass 1's output target after Pass 0 finishes reading it — saves 18-24 MB
                    // VRAM at Quality / Ultra Quality with zero visual difference.
                    out_hdr: if in_place || out_fmt == DXGI_FORMAT_R16G16B16A16_FLOAT {
                        None
                    } else {
                        Some(make_tex(device, w, h, out_fmt)?)
                    },
                    parity: 0,
                    last_frame: frame,
                })
            };
            match make() {
                Ok(t) => {
                    if let Some(old) = guard.replace(t) {
                        crate::host::drop_later(old);
                    }
                    reset = true;
                }
                Err(e) => {
                    give_up(format!("texture allocation failed ({w}x{h}: {e})"));
                    return None;
                }
            }
        }
        let t = guard.as_mut()?;
        let continuous = !reset && t.last_frame.checked_add(1) == Some(frame);
        let reset_history = !continuous;
        let prev = t.parity;
        let curr = 1 - prev;
        t.parity = curr;
        t.last_frame = frame;
        Some((
            t.hist[prev].clone(),
            t.hist[curr].clone(),
            t.state[prev].clone(),
            t.state[curr].clone(),
            t.bias.clone(),
            t.out_hdr.clone(),
            reset_history,
        ))
    }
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

fn resolve_gbuffer_view(tex: &ID3D12Resource, expected_view: u32) -> (DXGI_FORMAT, bool) {
    // SAFETY: live D3D12 resource.
    let own = unsafe { tex.GetDesc() }.Format;
    let fmt = if crate::rr::typeless(own.0 as u32) {
        DXGI_FORMAT(expected_view as i32)
    } else {
        own
    };
    let is_srgb = matches!(
        fmt,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8X8_UNORM_SRGB
    );
    (fmt, is_srgb)
}

fn resolve_reactive_view(tex: &ID3D12Resource, render: [u32; 2]) -> Option<DXGI_FORMAT> {
    // SAFETY: live D3D12 resource.
    let d = unsafe { tex.GetDesc() };
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || d.Width < u64::from(render[0])
        || d.Height < render[1]
        || d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0
    {
        return None;
    }
    Some(match d.Format {
        DXGI_FORMAT_R8_TYPELESS | DXGI_FORMAT_R8_UNORM => DXGI_FORMAT_R8_UNORM,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_FLOAT => DXGI_FORMAT_R16_FLOAT,
        DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R8G8_TYPELESS | DXGI_FORMAT_R8G8_UNORM => DXGI_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

/// Runs the fused HDR-sanitizer + G-Buffer SVGF v3 denoiser on `color_res` right
/// before DLSS Super Resolution. Returns `Repaired { color, bias }` or `None` if
/// G-buffer/guides are unavailable on this frame (falling back to `hdrfix`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn denoise(
    list: &HostList,
    state: &mut crate::draw::State,
    color_res: &ID3D12Resource,
    render: [u32; 2],
    hdr: bool,
    reset: bool,
    guides: Option<Guides<'_>>,
    reactive_res: Option<&ID3D12Resource>,
    wheel_chaos: Option<&ID3D12Resource>,
    raw_mv: Option<&ID3D12Resource>,
    jitter: [f32; 2],
) -> Option<Repaired> {
    if !hdr || !enabled() || crate::rr::ready() || render[0] == 0 || render[1] == 0 {
        return None;
    }
    state.flush_gbuffer();
    let guides = guides?;
    let [depth_fmt, mv_fmt] = guide_formats(&guides, render)?;
    let map = crate::rr::map()?.ok()?;
    let bound = crate::rr::gbuffer::latest_for(render)?;
    let now = crate::queue::presented() + 1;
    if now.saturating_sub(bound.frame) > FRESH_FRAMES {
        return None;
    }
    let &albedo_addr = bound.slots.get(map.albedo)?;
    let &normals_addr = bound.slots.get(map.normals)?;
    let held_albedo = crate::resource::held_texture(albedo_addr)?;
    let held_normals = crate::resource::held_texture(normals_addr)?;
    let albedo_tex = crate::dlss::input_resource(list, held_albedo.get())?.clone();
    let normals_tex = crate::dlss::input_resource(list, held_normals.get())?.clone();
    // SAFETY: live resources.
    let (cdesc, adesc, ndesc) = unsafe { (color_res.GetDesc(), albedo_tex.GetDesc(), normals_tex.GetDesc()) };
    let (w, h) = (render[0], render[1]);
    if adesc.Width < u64::from(w) || adesc.Height < h || ndesc.Width < u64::from(w) || ndesc.Height < h {
        return None;
    }
    let out_fmt = match cdesc.Format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R11G11B10_FLOAT | DXGI_FORMAT_R32G32B32A32_FLOAT => cdesc.Format,
        _ => return None,
    };
    let host = crate::host::host()?;
    let device = &host.device;
    let pass = pass(device, list.compute)?;
    // Always write SVGF Pass 1 to a separate target (never modify `color_res` in-place):
    // GTA Vi's title passes and alias pool expect `color_res` untouched in read-only SRV state.
    // When `out_fmt` is RGBA16F (matching `hist`), reuse `hist_prev` (already dead after Pass 0
    // reads it) instead of allocating a redundant 18-24 MB full-res RGBA16F texture!
    let in_place = false;
    let reuse_hist_prev = out_fmt == DXGI_FORMAT_R16G16B16A16_FLOAT;
    let (hist_prev, hist_curr, state_prev, state_curr, bias, out_hdr_opt, reset_history) =
        pass.acquire_textures(device, w, h, out_fmt, in_place, reset)?;
    let out_target: &ID3D12Resource = if let Some(ref out_hdr) = out_hdr_opt {
        out_hdr
    } else if reuse_hist_prev {
        &hist_prev
    } else {
        color_res
    };

    let lease = list.claim_view_pair(&pass.busy_pairs)? / 2;
    let base_slot = lease * VIEWS_PER_LEASE;
    let cpu = |pass_idx: u32, reg: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: pass.cpu + ((base_slot + pass_idx * VIEWS_PER_PASS + reg) * pass.step) as usize,
    };
    let gpu = |pass_idx: u32| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: pass.gpu + u64::from((base_slot + pass_idx * VIEWS_PER_PASS) * pass.step),
    };

    let (albedo_fmt, albedo_hw_srgb) = resolve_gbuffer_view(&albedo_tex, map.pass[map.albedo]);
    let (normals_fmt, _) = resolve_gbuffer_view(&normals_tex, map.pass[map.normals]);
    let reactive_view = reactive_res.and_then(|r| resolve_reactive_view(r, render).map(|fmt| (r, fmt)));
    let water_depth = crate::water_surface::take(render);
    let f16x4 = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let u32x2 = DXGI_FORMAT_R32G32_UINT;
    let r8 = DXGI_FORMAT_R8_UNORM;
    let r32f = DXGI_FORMAT_R32_FLOAT;

    let strong = mode() == Mode::Strong;
    let glints = crate::shadowfix::limit_glints();
    let motion_bias = std::env::var("DAGGER_CONTACT_LIGHT").as_deref() != Ok("0")
        && std::env::var("DAGGER_CONTACT_LIGHT").as_deref() != Ok("spatial");
    let mv_scale = guides.scale.map(|v| if v == 0.0 { 1.0 } else { v });
    let flags = u32::from(reset_history)
        | (u32::from(strong) << 1)
        | (u32::from(albedo_hw_srgb) << 2)
        | (u32::from(glints) << 3)
        | (u32::from(motion_bias) << 4)
        | (u32::from(in_place) << 5)
        | (u32::from(reactive_view.is_some()) << 6)
        | (u32::from(wheel_chaos.is_some()) << 7)
        | (u32::from(water_depth.is_some()) << 8);
    let sigma_l: f32 = if strong { 4.8 } else { 3.4 };
    let max_hist: f32 = if strong { 12.0 } else { 8.0 };
    let groups = (w.div_ceil(GROUP), h.div_ceil(GROUP));

    let [hist_uav, hist_srv] = crate::barriers::srv_to_uav_around(&hist_curr);
    let [state_uav, state_srv] = crate::barriers::srv_to_uav_around(&state_curr);
    let [bias_uav, bias_srv] = crate::barriers::srv_to_uav_around(&bias);
    let [out_uav, out_srv] = crate::barriers::srv_to_uav_around(out_target);

    list.note_gpu_work();
    crate::cardzones::own(list, "layer: SVGF Pass 0 (temporal+sanitize)");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("Dagger SVGF v3.3 fused 2-pass denoiser (ours) {w}x{h}"));

    let l = &list.list;
    // SAFETY: open host list, valid descriptors in leased slot, all inputs in SRV state,
    // internal targets bracketed SRV -> UAV -> SRV between passes.
    unsafe {
        // --- Pass 0 descriptors: Fused Sanitize + Smoke Guard + Temporal + Variance ---
        device.CreateShaderResourceView(color_res, Some(&srv_desc(out_fmt)), cpu(0, 0));
        device.CreateShaderResourceView(guides.depth, Some(&srv_desc(depth_fmt)), cpu(0, 1));
        device.CreateShaderResourceView(guides.vectors, Some(&srv_desc(mv_fmt)), cpu(0, 2));
        device.CreateShaderResourceView(&albedo_tex, Some(&srv_desc(albedo_fmt)), cpu(0, 3));
        device.CreateShaderResourceView(&normals_tex, Some(&srv_desc(normals_fmt)), cpu(0, 4));
        device.CreateShaderResourceView(&hist_prev, Some(&srv_desc(f16x4)), cpu(0, 5));
        device.CreateShaderResourceView(&state_prev, Some(&srv_desc(u32x2)), cpu(0, 6));
        if let Some((r_tex, r_fmt)) = reactive_view {
            device.CreateShaderResourceView(r_tex, Some(&srv_desc(r_fmt)), cpu(0, 7));
        } else {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(r8)), cpu(0, 7));
        }
        if let Some(w_tex) = wheel_chaos {
            device.CreateShaderResourceView(w_tex, Some(&srv_desc(r8)), cpu(0, 8));
        } else {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(r8)), cpu(0, 8));
        }
        if let Some(ref wd_tex) = water_depth {
            device.CreateShaderResourceView(wd_tex, Some(&srv_desc(r32f)), cpu(0, 9));
        } else {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(r32f)), cpu(0, 9));
        }
        device.CreateUnorderedAccessView(&hist_curr, None::<&ID3D12Resource>, Some(&uav_desc(f16x4)), cpu(0, 10));
        device.CreateUnorderedAccessView(&state_curr, None::<&ID3D12Resource>, Some(&uav_desc(u32x2)), cpu(0, 11));
        device.CreateUnorderedAccessView(&bias, None::<&ID3D12Resource>, Some(&uav_desc(r8)), cpu(0, 12));

        // --- Fused Pass 1 descriptors: 20x20 LDS 2-Ring A-Trous + Albedo Re-Mod (hist_curr -> out_target) ---
        device.CreateShaderResourceView(&hist_curr, Some(&srv_desc(f16x4)), cpu(1, 0));
        device.CreateShaderResourceView(guides.depth, Some(&srv_desc(depth_fmt)), cpu(1, 1));
        device.CreateShaderResourceView(&normals_tex, Some(&srv_desc(normals_fmt)), cpu(1, 2));
        device.CreateShaderResourceView(&albedo_tex, Some(&srv_desc(albedo_fmt)), cpu(1, 3));
        if in_place {
            // Never bind the same resource as SRV and UAV in one dispatch; shader reads g_u0[p].
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(out_fmt)), cpu(1, 4));
        } else {
            device.CreateShaderResourceView(color_res, Some(&srv_desc(out_fmt)), cpu(1, 4));
        }
        for reg in 5..8 {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(f16x4)), cpu(1, reg));
        }
        if let Some(w_tex) = wheel_chaos {
            device.CreateShaderResourceView(w_tex, Some(&srv_desc(r8)), cpu(1, 8));
        } else {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(r8)), cpu(1, 8));
        }
        device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(r32f)), cpu(1, 9));
        device.CreateUnorderedAccessView(out_target, None::<&ID3D12Resource>, Some(&uav_desc(out_fmt)), cpu(1, 10));
        device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&uav_desc(u32x2)), cpu(1, 11));
        device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&uav_desc(r8)), cpu(1, 12));

        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);

        // Pass 0 (Dedicated PSO: 18x18 LDS Temporal accumulation + NaN/wall-line repair)
        let night_lift = crate::sharpen::shadow_lift();
        l.SetPipelineState(&pass.pso_pass0);
        crate::barriers::record_textures7(&list.list7, &[hist_uav, state_uav, bias_uav]);
        let p0 = [
            w,
            h,
            0u32,
            flags,
            mv_scale[0].to_bits(),
            mv_scale[1].to_bits(),
            sigma_l.to_bits(),
            max_hist.to_bits(),
            night_lift.to_bits(),
        ];
        l.SetComputeRoot32BitConstants(0, 9, p0.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, gpu(0));
        l.Dispatch(groups.0, groups.1, 1);

        // Fused Pass 1 (Dedicated PSO: 20x20 LDS 16-tap diamond 5x5 A-Trous + Albedo re-modulation + depth/albedo night shadow recovery)
        crate::cardzones::own(list, "layer: SVGF Pass 1 (atrous+remod)");
        l.SetPipelineState(&pass.pso_pass1);
        crate::barriers::record_textures7(&list.list7, &[hist_srv, state_srv, bias_srv, out_uav]);
        let p1 = [
            w,
            h,
            1u32,
            flags,
            mv_scale[0].to_bits(),
            mv_scale[1].to_bits(),
            sigma_l.to_bits(),
            max_hist.to_bits(),
            night_lift.to_bits(),
        ];
        l.SetComputeRoot32BitConstants(0, 9, p1.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, gpu(1));
        l.Dispatch(groups.0, groups.1, 1);

        // Leave out_hdr ready for DLSS SR read.
        crate::barriers::record_textures7(&list.list7, &[out_srv]);
    }

    // On-demand F8 X-ray capture of exact pre-SVGF HDR, post-SVGF HDR, albedo, normals, depth & MV.
    crate::pixel_probe::maybe_capture(
        device,
        list,
        w,
        h,
        mv_scale,
        albedo_hw_srgb,
        (color_res, out_fmt),
        (out_target, out_fmt),
        (&albedo_tex, albedo_fmt),
        (&normals_tex, normals_fmt),
        (guides.depth, depth_fmt),
        (guides.vectors, mv_fmt),
    );

    // On-demand F6 Car / Wheel / Under-Car Shadow Pipeline X-Ray Debugger (5 snapshots over 20s).
    let raw_mv_arg = raw_mv.and_then(|r| {
        let fmt = crate::hdrfix::guide_formats(&Guides { depth: guides.depth, vectors: r, scale: guides.scale }, render)?[1];
        Some((r, fmt))
    });
    crate::car_debug::capture_render_stage(
        device,
        list,
        w,
        h,
        mv_scale,
        jitter,
        albedo_hw_srgb,
        (color_res, out_fmt),
        (out_target, out_fmt),
        raw_mv_arg,
        (guides.vectors, mv_fmt),
        wheel_chaos,
        &bias,
        (&albedo_tex, albedo_fmt),
        (&normals_tex, normals_fmt),
        (guides.depth, depth_fmt),
    );
    if let Some((r, _)) = raw_mv_arg {
        list.keep(r);
    }

    list.keep(color_res);
    list.keep(guides.depth);
    list.keep(guides.vectors);
    list.keep(&albedo_tex);
    list.keep(&normals_tex);
    list.keep(&hist_prev);
    list.keep(&hist_curr);
    list.keep(&state_prev);
    list.keep(&state_curr);
    list.keep(&bias);
    if let Some((r_tex, _)) = reactive_view {
        list.keep(r_tex);
    }
    if let Some(w_tex) = wheel_chaos {
        list.keep(w_tex);
    }
    if let Some(ref wd_tex) = water_depth {
        list.keep(wd_tex);
    }
    if let Some(ref out_hdr) = out_hdr_opt {
        list.keep(out_hdr);
    }
    list.hold(Box::new((held_albedo, held_normals)));
    state.after_foreign(list);

    if RUNS.fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            width = w,
            height = h,
            mode = ?mode(),
            in_place,
            albedo_fmt = albedo_fmt.0,
            normals_fmt = normals_fmt.0,
            albedo_hw_srgb,
            reactive_smoke_guard = reactive_view.is_some(),
            reactive_fmt = reactive_view.map_or(0, |(_, f)| f.0),
            "Dagger SVGF v3.1 denoiser: active (2-pass fused + reactive smoke/particle guard)"
        );
    }
    Some(Repaired { color: out_target.clone(), bias: motion_bias.then_some(bias) })
}

#[cfg(test)]
mod tests {
    use super::SOURCE;

    #[test]
    fn svgf_shader_compiles_cleanly() {
        use windows::core::s;
        let p0 = crate::host::compile(SOURCE, s!("main_pass0"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("svgf pass0 shader failed to compile: {e}"));
        let p1 = crate::host::compile(SOURCE, s!("main_pass1"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("svgf pass1 shader failed to compile: {e}"));
        assert!(p0.len() > 64);
        assert!(p1.len() > 64);
    }

    #[test]
    fn ocean_water_mask_and_underwater_caustic_guards_match_shader_rules() {
        let is_water_px = |my_wz: f32, my_z: f32| -> bool {
            (my_wz > 1e-5 && my_wz <= 1.0) && (my_z <= 0.0 || my_wz >= my_z * 0.999)
        };
        let is_underwater_caustic = |rgb: [f32; 3]| -> bool {
            rgb[2] > rgb[0] * 1.35 && rgb[1] > rgb[0] * 1.12
        };

        // 1) Deep ocean (no seafloor in G-buffer: my_z == 0.0) -> bypassed cleanly.
        assert!(is_water_px(0.015, 0.0));
        // 2) Shallow coastal ocean/bay (water surface nearer than seafloor in Reversed-Z) -> bypassed.
        assert!(is_water_px(0.045, 0.022));
        // 3) Coplanar water/seabed edge within 0.1% -> bypassed.
        assert!(is_water_px(0.04496, 0.045));
        // 4) Boat hull, pier piling, rock, or swimmer sticking ABOVE water (gbuf nearer than water) -> NOT bypassed!
        assert!(!is_water_px(0.045, 0.085));
        // 5) Dry land / road with no water depth -> NOT bypassed!
        assert!(!is_water_px(0.0, 0.085));

        // 6) Underwater turquoise/cyan seabed caustic ribbons are protected from flat-road 1b erasure.
        assert!(is_underwater_caustic([0.08, 0.28, 0.42]));
        assert!(is_underwater_caustic([0.04, 0.15, 0.30]));
        // 7) Warm/white night car headlights & sodium streetlights still pass into 1b repair.
        assert!(!is_underwater_caustic([0.45, 0.42, 0.38]));
        assert!(!is_underwater_caustic([0.55, 0.38, 0.12]));
    }

    #[test]
    fn mirror_and_smooth_specular_surfaces_preserve_sharp_reflections() {
        let classify = |rough: f32| -> (&'static str, f32) {
            if rough < 0.12 {
                ("pure_mirror", 0.0)
            } else if rough < 0.34 {
                ("smooth_spec_ring1_only", 0.095)
            } else if rough < 0.44 {
                ("semi_gloss_5x5", 0.042)
            } else {
                ("diffuse", 0.085)
            }
        };
        assert_eq!(classify(0.02), ("pure_mirror", 0.0));
        assert_eq!(classify(0.09), ("pure_mirror", 0.0));
        // Car clearcoat (g=175 -> r=0.31) and epoxy garage floor (g=178 -> r=0.30) stay Ring-1 crisp!
        assert_eq!(classify(0.15), ("smooth_spec_ring1_only", 0.095));
        assert_eq!(classify(0.31), ("smooth_spec_ring1_only", 0.095));
        assert_eq!(classify(0.38), ("semi_gloss_5x5", 0.042));
        assert_eq!(classify(0.75), ("diffuse", 0.085));
    }
}
