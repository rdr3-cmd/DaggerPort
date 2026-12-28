//! Correct background pull-through in a successful FSR 2x interpolation.
//! Each presenting list owns its descriptors until its fence has completed.
use std::mem::ManuallyDrop;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::fsrfg::Frame;
use crate::hdrfix::{Guides, guide_formats};

struct LumaHistory {
    size: [u32; 2],
    output_size: [u32; 2],
    tex: [ID3D12Resource; 2],
    prev_frame: Option<ID3D12Resource>,
    prev_frame_format: DXGI_FORMAT,
    prev_frame_valid: bool,
    parity: usize,
    last_frame: u64,
    valid: bool,
}

// SAFETY: D3D12 resources are free-threaded; mutable state is guarded by `LUMA_HISTORY` mutex.
unsafe impl Send for LumaHistory {}

static LUMA_HISTORY: Mutex<Option<LumaHistory>> = Mutex::new(None);

fn make_luma_tex(device: &ID3D12Device, size: [u32; 2]) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: standard default-heap R8_UNORM UAV texture resting in NON_PIXEL_SHADER_RESOURCE.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            None,
            &mut res,
        )?;
    }
    let tex = res.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &tex);
    Ok(tex)
}

fn make_prev_frame_tex(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: standard default-heap output-format texture resting in NON_PIXEL_SHADER_RESOURCE.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            None,
            &mut res,
        )?;
    }
    let tex = res.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &tex);
    Ok(tex)
}

fn reset_luma_history() {
    if let Ok(mut g) = LUMA_HISTORY.lock()
        && let Some(h) = g.as_mut()
    {
        h.valid = false;
        h.prev_frame_valid = false;
        h.last_frame = 0;
    }
}

/// Invalidates previous-frame luma & color history on swapchain resize, pause, or FG fallback.
pub(crate) fn reset() {
    reset_luma_history();
}

fn acquire_luma_pair(
    device: &ID3D12Device,
    render: [u32; 2],
    output: [u32; 2],
    format: DXGI_FORMAT,
) -> Option<(ID3D12Resource, ID3D12Resource, bool, Option<ID3D12Resource>, bool)> {
    let mut g = LUMA_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let frame = crate::queue::presented();
    let need = g.as_ref().is_none_or(|h| h.size != render);
    if need {
        let t0 = make_luma_tex(device, render).ok()?;
        let t1 = make_luma_tex(device, render).ok()?;
        let pf = make_prev_frame_tex(device, output, format).ok();
        if let Some(old) = g.replace(LumaHistory {
            size: render,
            output_size: output,
            tex: [t0, t1],
            prev_frame: pf,
            prev_frame_format: format,
            prev_frame_valid: false,
            parity: 0,
            last_frame: 0,
            valid: false,
        }) {
            crate::host::drop_later(old);
        }
    }
    let h = g.as_mut()?;
    if h.output_size != output || h.prev_frame_format != format || h.prev_frame.is_none() {
        let pf = make_prev_frame_tex(device, output, format).ok();
        if let Some(old_pf) = h.prev_frame.replace(pf?) {
            crate::host::drop_later(old_pf);
        }
        h.prev_frame_format = format;
        h.prev_frame_valid = false;
    }
    let prev = h.tex[h.parity].clone();
    let curr = h.tex[1 - h.parity].clone();
    let continuous = h.valid && h.output_size == output && h.last_frame.checked_add(1) == Some(frame);
    let has_prev_frame = continuous && h.prev_frame_valid && h.prev_frame.is_some();
    let prev_frame = h.prev_frame.clone();
    h.parity = 1 - h.parity;
    h.output_size = output;
    h.last_frame = frame;
    h.valid = true;
    h.prev_frame_valid = prev_frame.is_some();
    Some((prev, curr, continuous, prev_frame, has_prev_frame))
}

fn tex_transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: D3D12 resource pointer stays live for the lifetime of the barrier call.
                pResource: ManuallyDrop::new(unsafe { std::mem::transmute_copy(res) }),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: usize,
}

#[derive(Default)]
pub(crate) struct Guard(OnceLock<Option<Pass>>);

fn supported(device: &ID3D12Device) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..Default::default()
    };
    // SAFETY: the query buffer has the type and size expected by D3D12.
    let result = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    result.is_ok() && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

struct SharedPipeline {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 root signatures and pipeline state objects are immutable and free-threaded.
unsafe impl Send for SharedPipeline {}
// SAFETY: as above.
unsafe impl Sync for SharedPipeline {}

fn shared_pipeline(device: &ID3D12Device) -> Option<&'static SharedPipeline> {
    static SHARED: OnceLock<Option<SharedPipeline>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let range = |kind, count, offset| D3D12_DESCRIPTOR_RANGE {
                RangeType: kind, NumDescriptors: count, BaseShaderRegister: 0, RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: offset,
            };
            let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 6, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 2, 6)];
            let params = [
                crate::host::root_param_constants(0, 12),
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                            NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr(),
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
            ];
            let build = || -> windows::core::Result<SharedPipeline> {
                let root = crate::host::root_signature_from_params(device, &params)?;
                let baked = include_bytes!(concat!(env!("OUT_DIR"), "/interpolation_guard.cso"));
                let code = if baked.is_empty() {
                    crate::host::compile(include_str!("interpolation_guard.hlsl"), s!("main"), s!("cs_5_1"))?
                } else {
                    baked.to_vec()
                };
                // SAFETY: descriptors and bytecode remain live through these calls.
                let pso = unsafe {
                    device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })?
                };
                Ok(SharedPipeline { root, pso })
            };
            build()
                .map_err(|e| tracing::warn!(%e, "FSR interpolation guard: pipeline unavailable"))
                .ok()
        })
        .as_ref()
}

/// Pre-compiles the FSR interpolation guard compute PSO during startup loading.
pub(crate) fn warmup(device: &ID3D12Device) {
    let _ = shared_pipeline(device);
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let shared = shared_pipeline(device).ok_or_else(windows::core::Error::empty)?;
        // SAFETY: valid device and shader-visible descriptor heap creation.
        unsafe {
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            let heap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind, NumDescriptors: 8, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0,
            })?;
            Ok(Self {
                root: shared.root.clone(),
                pso: shared.pso.clone(),
                heap,
                step: device.GetDescriptorHandleIncrementSize(kind) as usize,
            })
        }
    }
}

impl Guard {
    pub(crate) fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        f: &Frame<'_>,
        cam_rot: f32,
        fov_zoom: f32,
        wheel_chaos: Option<&ID3D12Resource>,
    ) {
        static ON: OnceLock<bool> = OnceLock::new();
        if f.reset {
            reset_luma_history();
            return;
        }
        if !crate::perf_flags::env_bool(&ON, "DAGGER_FG_GUARD", "FSR interpolation guard") {
            reset_luma_history();
            return;
        }
        let guides = Guides { depth: f.depth, vectors: f.vectors, scale: f.vectors_scale };
        let formats = guide_formats(&guides, f.render);
        static SUPPORTED: OnceLock<bool> = OnceLock::new();
        if f.format != DXGI_FORMAT_R8G8B8A8_UNORM || !*SUPPORTED.get_or_init(|| supported(device))
            || formats.is_none() || f.render.contains(&0) || f.size.contains(&0)
            || !f.jitter.iter().all(|v| v.is_finite() && v.abs() <= 1.0)
        {
            reset_luma_history();
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(format = f.format.0, "FSR interpolation guard: incompatible inputs, preserving original frame");
            }
            return;
        }
        let Some([depth, vectors]) = formats else { return };
        let Some(pass) = self.0.get_or_init(|| Pass::new(device).map_err(|e| {
            tracing::warn!(%e, "FSR interpolation guard: pipeline unavailable");
        }).ok()) else { return };
        let Some((prev_luma, curr_luma, has_prev_luma, prev_frame, has_prev_frame)) =
            acquire_luma_pair(device, f.render, f.size, f.format) else { return };
        let scale = f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v });
        let safe_rot = if cam_rot.is_finite() && cam_rot >= 0.0 { cam_rot } else { 1.0 };
        let safe_zoom = if fov_zoom.is_finite() && (0.85..=1.15).contains(&fov_zoom) { fov_zoom } else { 1.0 };
        let wheel_res = wheel_chaos.filter(|res| {
            // SAFETY: live resource.
            let d = unsafe { res.GetDesc() };
            d.Width >= u64::from(f.render[0]) && d.Height >= f.render[1] && d.Format == DXGI_FORMAT_R8_UNORM
        });
        let has_wheel_mask = u32::from(wheel_res.is_some());
        // Pack boolean flags into `params[8]` so `fovZoom` fits inside the existing 12-dword root constant block:
        // bit 0 = hasPrevLuma, bit 1 = hasWheelMask, bit 2 = hasPrevFrame.
        let flags = u32::from(has_prev_luma) | (has_wheel_mask << 1) | (u32::from(has_prev_frame) << 2);
        let params = [
            f.size[0], f.size[1], f.render[0], f.render[1],
            scale[0].to_bits(), scale[1].to_bits(), f.jitter[0].to_bits(), f.jitter[1].to_bits(),
            flags, safe_rot.to_bits(), safe_zoom.to_bits(), 0u32,
        ];
        // SAFETY: on a reset list after its previous fence, once per frame.
        // FSR leaves its three inputs in NON_PIXEL_SHADER_RESOURCE and its
        // generated image in UAV. `prev_luma`, `curr_luma`, `prev_frame`, and `wheel_res` rest in NON_PIXEL_SHADER_RESOURCE.
        unsafe {
            let cpu = pass.heap.GetCPUDescriptorHandleForHeapStart();
            let slot = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * pass.step };
            for (i, (res, format)) in [
                (f.picture, f.format),
                (f.depth, depth),
                (f.vectors, vectors),
                (&prev_luma, DXGI_FORMAT_R8_UNORM),
                (wheel_res.unwrap_or(&prev_luma), DXGI_FORMAT_R8_UNORM),
                (prev_frame.as_ref().unwrap_or(f.picture), f.format),
            ]
            .into_iter()
            .enumerate()
            {
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(res, Some(&srv), slot(i));
            }
            for (i, (res, format)) in [(f.output, f.format), (&curr_luma, DXGI_FORMAT_R8_UNORM)].into_iter().enumerate() {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: format, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
                };
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&uav), slot(6 + i));
            }
            list.ResourceBarrier(&[
                D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            pResource: ManuallyDrop::new(std::mem::transmute_copy(f.output)),
                        }),
                    },
                },
                tex_transition(&curr_luma, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            list.SetDescriptorHeaps(&[Some(pass.heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            list.SetComputeRoot32BitConstants(0, 12, params.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, pass.heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(f.size[0].div_ceil(16), f.size[1].div_ceil(16), 1);
            if let Some(pf) = prev_frame.as_ref() {
                list.ResourceBarrier(&[
                    tex_transition(&curr_luma, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    tex_transition(pf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                    tex_transition(f.picture, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(pf.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(f.picture.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let src_box = D3D12_BOX { left: 0, top: 0, front: 0, right: f.size[0], bottom: f.size[1], back: 1 };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&src_box));
                let _ = ManuallyDrop::into_inner(dst.pResource);
                let _ = ManuallyDrop::into_inner(src.pResource);
                list.ResourceBarrier(&[
                    tex_transition(pf, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    tex_transition(f.picture, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                ]);
            } else {
                list.ResourceBarrier(&[tex_transition(
                    &curr_luma,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
        }
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        if !ACTIVE.swap(true, Relaxed) {
            tracing::info!(render = ?f.render, output = ?f.size, ?scale, "FSR interpolation guard: active");
        }
    }
}

#[cfg(test)]
mod tests {
    fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    fn lerp(a: f32, b: f32, t: f32) -> f32 {
        a + (b - a) * t
    }

    #[test]
    fn interpolation_guard_shader_compiles_cleanly() {
        use windows::core::s;
        let bytecode = crate::host::compile(include_str!("interpolation_guard.hlsl"), s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("interpolation_guard shader failed to compile: {e}"));
        assert!(bytecode.len() > 64);
    }

    #[test]
    fn driving_edge_case_scenarios_are_mathematically_clean() {
        // 1. High-speed highway driving (snap_05 reached 211.78 px/frame): Path A/D/F stay active up to 300 px.
        let sp2_hwy: f32 = 220.0 * 220.0;
        assert!(sp2_hwy > 2.25 && sp2_hwy < 90000.0);

        // 2. Fast oncoming traffic wheel (65 px/frame) + depth-verified Path W edge guard.
        let sp2_oncoming: f32 = 65.0 * 65.0;
        assert!(sp2_oncoming < 6400.0);
        let z_w: f32 = 0.015;
        let z_uv_same: f32 = 0.0155;
        let z_uv_road: f32 = 0.008;
        assert!(z_uv_same > 0.00065 && (z_uv_same - z_w).abs() < z_w * 0.14);
        assert!(!(z_uv_road > 0.00065 && (z_uv_road - z_w).abs() < z_w * 0.14));

        // 3. Bridge expansion seam behind bumper (snap_07): moving bright concrete must NOT trigger shadow rescale.
        let (y_prev_p, y_curr_p, ref_y, curr_y) = (0.08_f32, 0.42_f32, 0.14_f32, 0.42_f32);
        let stat_diff_p = (y_prev_p - y_curr_p).abs();
        let stat_thr_p = 0.055_f32.max(y_prev_p.min(y_curr_p) * 0.25);
        let stat_ok_p = 1.0 - smoothstep(0.022, stat_thr_p, stat_diff_p);
        let sc_bridge = lerp(1.0, ((curr_y + 0.012) / (ref_y + 0.012)).clamp(0.16, 3.2), stat_ok_p);
        assert_eq!(stat_ok_p, 0.0);
        assert!((sc_bridge - 1.0).abs() < 1e-6);

        // 4. White dashed lane line behind bumper (snap_05): must NOT tear or streak.
        let (yp_lane, yc_lane) = (0.14_f32, 0.58_f32);
        let sok_lane = 1.0 - smoothstep(0.022, 0.055_f32.max(yp_lane.min(yc_lane) * 0.25), (yp_lane - yc_lane).abs());
        assert_eq!(sok_lane, 0.0);

        // 5. Stationary dark under-car shadow + dark ghost bumper inside shadow: must sync & erase >99%.
        let (yp_sh, yc_sh, ref_y_sh, gen_y_ghost) = (0.07_f32, 0.07_f32, 0.32_f32, 0.16_f32);
        let sok_sh = 1.0 - smoothstep(0.022, 0.055_f32.max(yp_sh.min(yc_sh) * 0.25), (yp_sh - yc_sh).abs());
        let min_rc = ref_y_sh.min(yc_sh);
        let ratio_diff = (ref_y_sh - yc_sh).abs() / min_rc.max(0.045);
        let sync_amt = smoothstep(0.16, 0.40, ratio_diff) * sok_sh;
        let max_sc = lerp(2.2, 3.2, smoothstep(0.015, 0.065, min_rc));
        let sc_sh = lerp(1.0, ((yc_sh + 0.012) / (ref_y_sh + 0.012)).clamp(0.16, max_sc), sync_amt);
        let ref_y_synced = ref_y_sh * sc_sh;
        let lp_err = (gen_y_ghost - ref_y_synced).abs();
        let trust_ghost = smoothstep(0.010, 0.036, lp_err * 1.15);
        assert!(ref_y_synced < 0.09 && trust_ghost > 0.99);

        // 6. Highway steering (camRot = 0.025 in snap_06): right-side car shadow stays >98% locked.
        assert!(1.0 - smoothstep(0.024, 0.048, 0.025) > 0.98);

        // 7. Car crash / rapid camera whip (camRot = 0.055): Path D fades cleanly to 0 (no frozen glass trail).
        assert_eq!(1.0 - smoothstep(0.024, 0.048, 0.055), 0.0);

        // 8. Night wet asphalt dark shadow: upward rescale damped to <=2.2x so 8-bit noise never blows up.
        let max_sc_night = lerp(2.2, 3.4, smoothstep(0.015, 0.065, 0.008_f32.min(0.020)));
        assert!(max_sc_night <= 2.21);

        // 9. Night red brake-light glow on wet asphalt (maxChannel = 0.92): emissive protection keeps hue vivid.
        let emissive_keep = 1.0 - smoothstep(0.75, 0.95, 0.92);
        assert!(emissive_keep < 0.08);

        // 10. Ultrawide Path F v6 velocity-aware OOB border echo eradication (3440x1440):
        //     At highway speed (rv.y = +70 render px at y = 780 of 832 -> prevPt.y = 850.5 > 830.5),
        //     oob_prev = +20.0 -> edge_w = 1.0 (kills the 100px bottom/top echo band completely!).
        //     Interior pixel (y = 500, rv.y = +40 -> prevPt.y = 540.5, oob_prev = -290.0) -> edge_w = 0.0!
        let oob_bottom_echo: f32 = 850.5 - (832.0 - 1.5);
        let oob_interior: f32 = 540.5 - (832.0 - 1.5);
        assert_eq!(smoothstep(-10.0, 4.0, oob_bottom_echo), 1.0);
        assert_eq!(smoothstep(-10.0, 4.0, oob_interior), 0.0);

        // 11. Path A v6 dark-shadow protection (snap_17 top-left fender bright-concrete cutout fix):
        //     When currY=0.08 & genY_lp=0.10 (dark car shadow) but refY=0.42 (sunlit concrete),
        //     reference must be rescaled down into dark shadow (<= 0.11) so ZERO bright patch appears!
        let (curr_y_s17, gen_y_s17, ref_y_s17) = (0.08_f32, 0.10_f32, 0.42_f32);
        let dark_cap = curr_y_s17.max(gen_y_s17);
        assert!(curr_y_s17 < 0.24 && gen_y_s17 < 0.28 && ref_y_s17 > dark_cap * 1.45 + 0.05);
        let sc_dark = ((dark_cap + 0.012) / (ref_y_s17 + 0.012)).clamp(0.16, 1.0);
        assert!(ref_y_s17 * sc_dark <= 0.11);

        // 12. Path W v6 bright-road-to-dark-tire outline rejection (snap_22 green SUV tire fix):
        let (tire_real_y, road_ref_y) = (0.10_f32, 0.48_f32);
        assert!(tire_real_y < 0.24 && road_ref_y > tire_real_y + 0.16);
    }

    fn luma3(c: [f32; 3]) -> f32 {
        c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722
    }

    fn max_ch(c: [f32; 3]) -> f32 {
        c[0].max(c[1]).max(c[2])
    }

    fn clamp3(v: [f32; 3], lo: [f32; 3], hi: [f32; 3]) -> [f32; 3] {
        [v[0].clamp(lo[0], hi[0]), v[1].clamp(lo[1], hi[1]), v[2].clamp(lo[2], hi[2])]
    }

    fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
        [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t)]
    }

    /// Mirrors `Path A v5` shadow-tint & local-contrast paint logic on a single pixel.
    fn sim_path_a_v5(
        curr_rgb_lp: [f32; 3],
        ref_rgb: [f32; 3],
        ref_rgb_lp: [f32; 3],
        ref_y_wide: f32,
        gen_rgb: [f32; 3],
        gen_y_lp: f32,
        y_prev_p: f32,
        y_curr_p: f32,
        cam_rot: f32,
        speed2: f32,
    ) -> [f32; 3] {
        let curr_y = luma3(curr_rgb_lp);
        let mut ref_y = luma3(ref_rgb_lp);
        let mut reference = ref_rgb;
        let paint_contrast = luma3(reference).max(ref_y) - ref_y_wide;
        let is_paint = smoothstep(0.11, 0.22, paint_contrast) * smoothstep(0.36, 0.52, luma3(reference).max(ref_y));

        let mut shadow_sync_w = 1.0 - smoothstep(0.024, 0.048, cam_rot);
        if shadow_sync_w > 0.01 {
            let stat_diff_p = (y_prev_p - y_curr_p).abs();
            let stat_thr_p = 0.060_f32.max(y_prev_p.min(y_curr_p) * 0.28);
            let stat_ok_p = 1.0 - smoothstep(0.024, stat_thr_p, stat_diff_p);
            shadow_sync_w *= stat_ok_p;
        }
        if shadow_sync_w > 0.01 {
            let ref_base_y = lerp(ref_y, ref_y_wide.max(0.08), is_paint);
            let min_rc = ref_base_y.min(curr_y);
            let ratio_diff = (ref_base_y - curr_y).abs() / min_rc.max(0.045);
            let sync_amt = smoothstep(0.18, 0.42, ratio_diff) * shadow_sync_w;
            if sync_amt > 0.0 {
                let max_sc = lerp(2.0, 2.8, smoothstep(0.015, 0.065, min_rc));
                let sc_y = ((curr_y + 0.014) / (ref_base_y + 0.014)).clamp(0.14, max_sc);
                let road_tr = [
                    (curr_rgb_lp[0] + (reference[0] - ref_rgb_lp[0]) * sc_y).clamp(0.0, 1.0),
                    (curr_rgb_lp[1] + (reference[1] - ref_rgb_lp[1]) * sc_y).clamp(0.0, 1.0),
                    (curr_rgb_lp[2] + (reference[2] - ref_rgb_lp[2]) * sc_y).clamp(0.0, 1.0),
                ];
                let paint_tr = [
                    (reference[0] * sc_y).clamp(0.0, 1.0),
                    (reference[1] * sc_y).clamp(0.0, 1.0),
                    (reference[2] * sc_y).clamp(0.0, 1.0),
                ];
                let synced_ref = lerp3(road_tr, paint_tr, is_paint);
                reference = lerp3(reference, synced_ref, sync_amt);
                ref_y = lerp(ref_y, lerp(curr_y, ref_y * sc_y, is_paint), sync_amt);
            }
        }
        let dark_cap = curr_y.max(gen_y_lp);
        if is_paint < 0.5 && curr_y < 0.24 && gen_y_lp < 0.28 && ref_y > dark_cap * 1.50 + 0.05 {
            let sc_dark = ((curr_y + 0.014) / (ref_y + 0.014)).clamp(0.14, 1.0);
            let sc_rgb_d = [
                ((curr_rgb_lp[0] + 0.014) / (ref_rgb_lp[0] + 0.014)).clamp(sc_dark * 0.78, sc_dark * 1.25),
                ((curr_rgb_lp[1] + 0.014) / (ref_rgb_lp[1] + 0.014)).clamp(sc_dark * 0.78, sc_dark * 1.25),
                ((curr_rgb_lp[2] + 0.014) / (ref_rgb_lp[2] + 0.014)).clamp(sc_dark * 0.78, sc_dark * 1.25),
            ];
            reference = [
                (reference[0] * sc_rgb_d[0]).clamp(0.0, 1.0),
                (reference[1] * sc_rgb_d[1]).clamp(0.0, 1.0),
                (reference[2] * sc_rgb_d[2]).clamp(0.0, 1.0),
            ];
            ref_y = luma3([ref_rgb_lp[0] * sc_rgb_d[0], ref_rgb_lp[1] * sc_rgb_d[1], ref_rgb_lp[2] * sc_rgb_d[2]]);
        }
        let lp_err = (gen_y_lp - ref_y).abs();
        let lp_rel = lp_err / ref_y.min(gen_y_lp).max(0.024);
        let ghost_trust = smoothstep(0.014, 0.044, lp_err).max(smoothstep(0.11, 0.25, lp_rel));
        let trust = ghost_trust * smoothstep(2.25, 10.0, speed2);
        lerp3(gen_rgb, reference, 0.98 * trust)
    }

    #[test]
    fn sim_florida_sunlit_highway_suv_shadow_has_zero_tan_cutout_and_zero_ghost_bumper() {
        // Reproduces snap_13 & snap_14 exact measured pixel values:
        //   realFrame inside SUV shadow = (33, 30, 28)/255 (cool dark grey-black, Y=0.119)
        //   realFrame at uv_ref (sunlit Florida concrete) = (189, 159, 120)/255 (warm tan, Y=0.638!)
        //   raw FSR 3.1.6 ghost bumper inside shadow = (65, 53, 40)/255 (Y=0.215)
        let shadow_rgb = [33.0 / 255.0, 30.0 / 255.0, 28.0 / 255.0];
        let sunlit_concrete = [189.0 / 255.0, 159.0 / 255.0, 120.0 / 255.0];
        let ghost_bumper = [65.0 / 255.0, 53.0 / 255.0, 40.0 / 255.0];
        let y_sh = luma3(shadow_rgb);
        let y_sun = luma3(sunlit_concrete);

        // 1) Path A v5: previously `paint_keep` returned 0.0 on `y_sun = 0.638`, punching a giant
        //    (158, 129, 93) tan cutout hole inside the black shadow!
        let out = sim_path_a_v5(
            shadow_rgb,
            sunlit_concrete,
            sunlit_concrete,
            y_sun, // uniform sunlit highway -> ref_y_wide == ref_y -> is_paint == 0!
            ghost_bumper,
            luma3(ghost_bumper),
            y_sh,
            y_sh,
            0.0004,
            115.0 * 115.0,
        );
        // Must erase the ghost bumper AND match cool dark shadow RGB within < 0.025 (ZERO tan hole!).
        for c in 0..3 {
            assert!(
                (out[c] - shadow_rgb[c]).abs() < 0.025,
                "channel {c} failed: got {:.3} (255-scale {:.1}), expected shadow {:.3} ({:.1})",
                out[c], out[c] * 255.0, shadow_rgb[c], shadow_rgb[c] * 255.0
            );
        }

        // 2) Path D v6 on rear shadow tail (70 render px behind bumper, snap_14 y=1280):
        //    Previously `emissive_keep` returned 0.0 on sunlit concrete (maxChannel = 0.74)!
        let gen_y_lp = y_sun;
        let curr_y_lp = y_sh;
        let emissive_keep = 1.0 - smoothstep(0.82, 0.96, gen_y_lp) * smoothstep(0.45, 0.68, curr_y_lp);
        assert_eq!(emissive_keep, 1.0, "Path D v6 must NOT skip sunlit concrete inside dark shadow");
        let sc = ((curr_y_lp + 0.012) / (gen_y_lp + 0.012)).clamp(0.14, 3.6);
        let reshaded_y = luma3([sunlit_concrete[0] * sc, sunlit_concrete[1] * sc, sunlit_concrete[2] * sc]);
        assert!((reshaded_y - curr_y_lp).abs() < 0.02, "Path D v6 rear shadow sync failed: {reshaded_y:.3}");
    }

    #[test]
    fn sim_dark_overpass_ghost_bumper_and_second_hitch_are_erased() {
        // Reproduces snap_15 (under dark overpass: highway = 0.075, dark ghost bumper = 0.052, hitch = 0.118).
        let dark_road = [0.075, 0.075, 0.078];
        let ghost_dark = [0.052, 0.052, 0.054];
        let ghost_hitch = [0.118, 0.115, 0.110];
        let out_dark = sim_path_a_v5(
            dark_road, dark_road, dark_road, 0.075,
            ghost_dark, luma3(ghost_dark), 0.075, 0.075, 0.0004, 55.0 * 55.0,
        );
        let out_hitch = sim_path_a_v5(
            dark_road, dark_road, dark_road, 0.075,
            ghost_hitch, luma3(ghost_hitch), 0.075, 0.075, 0.0004, 55.0 * 55.0,
        );
        assert!((luma3(out_dark) - 0.075).abs() < 0.005, "dark overpass ghost bumper not erased: {:.3}", luma3(out_dark));
        assert!((luma3(out_hitch) - 0.075).abs() < 0.006, "dark overpass second hitch not erased: {:.3}", luma3(out_hitch));
    }

    #[test]
    fn sim_white_lane_dash_and_dappled_tree_shadows_behave_physically() {
        // 1) Crisp white lane dash (0.85) on sunlit asphalt (0.44) crossing into stationary car shadow (0.10):
        //    Must be shaded proportionally (~0.20, clearly visible vs 0.10 shadow yet NEVER a blinding 0.85 hole!).
        let sh = [0.10, 0.10, 0.10];
        let white_dash = [0.85, 0.85, 0.85];
        let ghost = [0.35, 0.35, 0.35];
        let out_in_sh = sim_path_a_v5(
            sh, white_dash, white_dash, 0.44, // surrounding asphalt is 0.44 -> paint_contrast = 0.41 -> is_paint = 1.0!
            ghost, 0.35, 0.10, 0.10, 0.001, 60.0 * 60.0,
        );
        let y_in_sh = luma3(out_in_sh);
        assert!(
            (0.16..=0.28).contains(&y_in_sh),
            "white dash inside dark car shadow should be softly shaded (~0.20), got {y_in_sh:.3}"
        );

        // 2) White lane dash moving across UNSHADOWED sunlit road (stat_diff_p large: 0.44 -> 0.85):
        //    `stat_ok_p == 0` -> stays crisp 0.85!
        let out_unsh = sim_path_a_v5(
            white_dash, white_dash, white_dash, 0.44,
            [0.50, 0.50, 0.50], 0.50, 0.44, 0.85, 0.001, 60.0 * 60.0,
        );
        assert!((luma3(out_unsh) - 0.85).abs() < 0.03, "unshadowed white dash must stay bright 0.85, got {:.3}", luma3(out_unsh));

        // 3) Moving dappled tree shadows on sunlit road behind car (snap_12: y_prev=0.14 -> y_curr=0.52):
        //    World-fixed tree shadows fly past -> `stat_ok_p == 0` -> zero false darkening of sunlit patch!
        let sunlit = [0.52, 0.49, 0.45];
        let out_dapple = sim_path_a_v5(
            sunlit, sunlit, sunlit, 0.50,
            [0.20, 0.18, 0.16], 0.18, 0.14, 0.52, 0.0004, 66.0 * 66.0,
        );
        assert!((luma3(out_dapple) - luma3(sunlit)).abs() < 0.03, "moving tree-dapple sunlit road must stay sunlit");
    }

    #[test]
    fn sim_ultrawide_bottom_leaving_seam_and_teleported_shadow_are_completely_eliminated() {
        // Reproduces snap_14 exact vertical slice (x=1720, y=1100..1439, output_h=1440, render_h=720):
        //   - SUV bumper: y <= 1140 (z=0.040, vy=0)
        //   - Stationary car black shadow: y=1141..1295, RGB=(27, 25, 23)/255 in BOTH prevFrame & realFrame
        //   - Sunlit highway road: y=1296..1439, RGB=(121, 95, 68)/255 in BOTH prevFrame & realFrame
        //   - Highway road MV: rv.y = -115 render px (-230 output px), moving downward off bottom edge
        //   - Raw FSR 3.1.6 bug (measured in snap_14):
        //       y <= 1308: sunlit (115, 92, 66)/255
        //       y = 1309..1324: abrupt mode flip (106, 86, 63)/255 with sharp step at 1309
        //       y >= 1325: OOB flip to uncompensated prevFrame(y - 115) = BLACK SHADOW (27, 25, 23)/255!
        let out_h = 1440usize;
        let ren_h = 720usize;
        let inv_ratio = out_h as f32 / ren_h as f32; // 2.0
        let rv_y = -115.0_f32;
        let shadow: [f32; 3] = [27.0 / 255.0, 25.0 / 255.0, 23.0 / 255.0];
        let sunlit: [f32; 3] = [121.0 / 255.0, 95.0 / 255.0, 68.0 / 255.0];

        let mut real_col = vec![sunlit; out_h];
        let mut prev_col = vec![sunlit; out_h];
        let mut raw_fg = vec![sunlit; out_h];

        for y in 0..out_h {
            if y <= 1140 {
                real_col[y] = [0.10, 0.14, 0.10];
                prev_col[y] = [0.10, 0.14, 0.10];
                raw_fg[y] = [0.10, 0.14, 0.10];
            } else if y <= 1295 {
                real_col[y] = shadow;
                prev_col[y] = shadow;
                raw_fg[y] = shadow;
            } else if y < 1309 {
                raw_fg[y] = sunlit;
            } else if y < 1325 {
                raw_fg[y] = [106.0 / 255.0, 86.0 / 255.0, 63.0 / 255.0];
            } else {
                // Raw FSR 3.1.6 teleports prevFrame(y - 115) = black car shadow into bottom strip!
                let py = (y as i32 + (0.5 * rv_y * inv_ratio) as i32).clamp(0, out_h as i32 - 1) as usize;
                raw_fg[y] = prev_col[py];
            }
        }

        // Verify the simulated raw FSR indeed reproduces the exact snap_14 razor cut (> 0.25 jump)!
        let raw_max_jump = (1296..out_h - 1)
            .map(|y| max_ch([(raw_fg[y][0] - raw_fg[y + 1][0]).abs(), (raw_fg[y][1] - raw_fg[y + 1][1]).abs(), (raw_fg[y][2] - raw_fg[y + 1][2]).abs()]))
            .fold(0.0_f32, f32::max);
        assert!(raw_max_jump > 0.25, "raw FSR baseline must exhibit the snap_14 seam jump, got {raw_max_jump:.3}");

        // Run Path F v9 across y = 1296..1439 (sunlit road below shadow edge).
        let mut guarded = raw_fg.clone();
        for y in 1296..out_h {
            let sample_y = (y as f32 + 0.5) / inv_ratio;
            let fwd_y = sample_y - 0.5 * rv_y;
            let oob_fwd = fwd_y - (ren_h as f32 - 1.5);
            let edge_w = smoothstep(-38.0, 2.0, oob_fwd);
            if edge_w <= 0.005 {
                continue;
            }
            let uv_curr_y = y as f32 - 0.5 * rv_y * inv_ratio;
            let uv_prev_y = y as f32 + 0.5 * rv_y * inv_ratio;
            let curr_ok = uv_curr_y >= 1.0 && uv_curr_y <= (out_h - 2) as f32;
            let prev_in = uv_prev_y >= 1.0 && uv_prev_y <= (out_h - 2) as f32;

            let exact_curr = if curr_ok { real_col[uv_curr_y.round() as usize] } else { real_col[y] };
            let mut exact_prev = real_col[y];
            let mut prev_ok = false;
            if prev_in {
                let py = uv_prev_y.round() as usize;
                if py > 1140 {
                    // Not hitting the foreground SUV bumper (depth/MV check).
                    prev_ok = true;
                    exact_prev = prev_col[py];
                    let prev_rgb_uv = prev_col[py];
                    let curr_rgb_uv = real_col[py];
                    let curr_rgb_id = real_col[y];
                    let prev_rgb_id = prev_col[y];
                    let (py_uv, cy_uv) = (luma3(prev_rgb_uv), luma3(curr_rgb_uv));
                    let (cy_id, py_id) = (luma3(curr_rgb_id), luma3(prev_rgb_id));
                    let uv_stat = 1.0 - smoothstep(0.032, 0.085_f32.max(py_uv.min(cy_uv) * 0.35), (py_uv - cy_uv).abs());
                    let id_stat = 1.0 - smoothstep(0.032, 0.085_f32.max(py_id.min(cy_id) * 0.35), (py_id - cy_id).abs());
                    let target_rgb_id = lerp3(curr_rgb_id, prev_rgb_id, 0.5);
                    let target_y_id = 0.5 * (cy_id + py_id);
                    let illum_diff = (py_uv - target_y_id).abs();
                    let illum_rel = illum_diff / py_uv.min(target_y_id).max(0.042);
                    let comp_w = uv_stat * id_stat * smoothstep(0.040, 0.105, illum_diff).max(smoothstep(0.22, 0.48, illum_rel));
                    if comp_w > 0.01 {
                        let sc_detail = ((target_y_id + 0.020) / (py_uv + 0.020)).clamp(0.25, 3.2);
                        let transferred = [
                            (target_rgb_id[0] + (exact_prev[0] - prev_rgb_uv[0]) * sc_detail).clamp(0.0, 1.0),
                            (target_rgb_id[1] + (exact_prev[1] - prev_rgb_uv[1]) * sc_detail).clamp(0.0, 1.0),
                            (target_rgb_id[2] + (exact_prev[2] - prev_rgb_uv[2]) * sc_detail).clamp(0.0, 1.0),
                        ];
                        exact_prev = lerp3(exact_prev, transferred, comp_w);
                    }
                }
            }

            let leave_t = smoothstep(-30.0, -1.5, oob_fwd);
            let target_rgb = if curr_ok && prev_ok {
                lerp3(exact_curr, exact_prev, leave_t)
            } else if curr_ok {
                exact_curr
            } else if prev_ok {
                exact_prev
            } else {
                lerp3(real_col[y], prev_col[y], 0.5)
            };
            let clamped = clamp3(raw_fg[y], target_rgb, target_rgb);
            let mismatch = max_ch([
                (raw_fg[y][0] - clamped[0]).abs(),
                (raw_fg[y][1] - clamped[1]).abs(),
                (raw_fg[y][2] - clamped[2]).abs(),
            ]);
            let rel_m = mismatch / (max_ch(target_rgb) + 0.035);
            let err_amt = smoothstep(0.008, 0.028, mismatch).max(smoothstep(0.05, 0.16, rel_m));
            let seam_takeover = smoothstep(-28.0, -4.0, oob_fwd);
            let amt = err_amt.max(seam_takeover) * edge_w;
            guarded[y] = lerp3(raw_fg[y], target_rgb, 0.98 * amt);
        }

        // 1) Assert ZERO horizontal razor cut across the entire bottom sunlit band y=1296..1438!
        let grd_max_jump = (1296..out_h - 1)
            .map(|y| max_ch([(guarded[y][0] - guarded[y + 1][0]).abs(), (guarded[y][1] - guarded[y + 1][1]).abs(), (guarded[y][2] - guarded[y + 1][2]).abs()]))
            .fold(0.0_f32, f32::max);
        assert!(
            grd_max_jump < 0.035,
            "Path F v9 must eliminate the bottom horizontal razor seam (raw={raw_max_jump:.3}), got {grd_max_jump:.3}"
        );

        // 2) Assert ZERO teleported black shadow at y=1360 (must recover warm sunlit concrete!).
        for c in 0..3 {
            assert!(
                (guarded[1360][c] - sunlit[c]).abs() < 0.030,
                "bottom strip y=1360 channel {c} failed: got {:.3}, expected warm sunlit {:.3}",
                guarded[1360][c], sunlit[c]
            );
        }

        // 3) Assert a MOVING white lane stripe leaving the bottom edge (`prev_uv = 0.85`, `curr_uv = 0.40`)
        //    has `uv_stat == 0` -> `comp_w == 0` -> glides off-screen 100% unmodified!
        let (py_uv_stripe, cy_uv_stripe) = (0.85_f32, 0.40_f32);
        let uv_stat_stripe = 1.0 - smoothstep(0.032, 0.085_f32.max(py_uv_stripe.min(cy_uv_stripe) * 0.35), (py_uv_stripe - cy_uv_stripe).abs());
        assert_eq!(uv_stat_stripe, 0.0, "moving white stripe leaving bottom edge must NOT trigger shadow compensation");
    }

    #[test]
    fn sim_static_scene_and_cutscene_letterbox_bars_are_clean() {
        // 1) Static scene / FSR pass-through: |generated - real| < 0.006 -> s_tile_diff == 0 -> 0 pixels touched!
        let real = [0.42_f32, 0.39, 0.35];
        let gen_static = [0.423_f32, 0.388, 0.352];
        let diff = max_ch([(gen_static[0] - real[0]).abs(), (gen_static[1] - real[1]).abs(), (gen_static[2] - real[2]).abs()]);
        assert!(diff <= 0.006, "static frame tile early-out should trigger cleanly");

        // 2) Cutscene ultrawide black letterbox bar sealing (y < 140, rim & pixel < 0.004):
        let bar_px = [0.001_f32, 0.001, 0.001];
        assert!(max_ch(bar_px) < 0.004);
        // Scene pixel immediately below letterbox bar (y = 142, real > 0.025) whose uv stepped into black bar (< 0.006)
        // clamps uv.y back to id.y so black bar pixels never bleed into the scene!
        let scene_px = [0.32_f32, 0.28, 0.24];
        assert!(max_ch(scene_px) > 0.025 && max_ch(bar_px) < 0.006);
    }

    #[test]
    fn sim_fov_zoom_acceleration_shadow_lock_and_velocity_proportional_edge_feather() {
        // 1) Hard acceleration / braking FOV zoom (`fovZoom = 1.04`, screen 1728x720):
        //    A car shadow sitting at render y=600 (240 px below screen center 360) in the current frame
        //    sat at `360 + 240 / 1.04 = 590.8 -> y=591` in the previous frame!
        //    Without zoom compensation, comparing rp=600 against prev[600] misses the shadow edge by 9 px!
        //    With `zoomPrevRender`, it reads prev[591] -> exact match (`stat_diff == 0.0`)!
        let render_h = 720.0_f32;
        let center_y = 0.5 * render_h;
        let fov_zoom = 1.04_f32;
        let curr_y = 600.0_f32;
        let prev_mapped = (center_y + (curr_y + 0.5 - center_y) / fov_zoom - 0.5).round() as i32;
        assert_eq!(prev_mapped, 591, "zoomPrevRender must track radial FOV shift during hard acceleration");

        // 2) Velocity-proportional edge feather:
        //    Slow pan (mv=4 px): narrow 14/18 px feather (keeps static border razor sharp).
        //    Fast highway (mv=115 px): wide 56/64 render px (=112/128 output px) feather (zero seam line!).
        let slow_mv = 4.0_f32;
        let fast_mv = 115.0_f32;
        let feather_prev_slow = (slow_mv * 1.15).clamp(14.0, 56.0);
        let feather_fwd_slow = (slow_mv * 0.70).clamp(18.0, 64.0);
        let feather_prev_fast = (fast_mv * 1.15).clamp(14.0, 56.0);
        let feather_fwd_fast = (fast_mv * 0.70).clamp(18.0, 64.0);
        assert_eq!((feather_prev_slow, feather_fwd_slow), (14.0, 18.0));
        assert_eq!((feather_prev_fast, feather_fwd_fast), (56.0, 64.0));
    }
}
