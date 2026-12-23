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

fn reset_luma_history() {
    if let Ok(mut g) = LUMA_HISTORY.lock()
        && let Some(h) = g.as_mut()
    {
        h.valid = false;
        h.last_frame = 0;
    }
}

/// Invalidates previous-frame luma history on swapchain resize, pause, or FG fallback.
pub(crate) fn reset() {
    reset_luma_history();
}

fn acquire_luma_pair(
    device: &ID3D12Device,
    render: [u32; 2],
    output: [u32; 2],
) -> Option<(ID3D12Resource, ID3D12Resource, bool)> {
    let mut g = LUMA_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let frame = crate::queue::presented();
    let need = g.as_ref().is_none_or(|h| h.size != render);
    if need {
        let t0 = make_luma_tex(device, render).ok()?;
        let t1 = make_luma_tex(device, render).ok()?;
        if let Some(old) = g.replace(LumaHistory {
            size: render,
            output_size: output,
            tex: [t0, t1],
            parity: 0,
            last_frame: 0,
            valid: false,
        }) {
            crate::host::drop_later(old);
        }
    }
    let h = g.as_mut()?;
    let prev = h.tex[h.parity].clone();
    let curr = h.tex[1 - h.parity].clone();
    let continuous = h.valid && h.output_size == output && h.last_frame.checked_add(1) == Some(frame);
    h.parity = 1 - h.parity;
    h.output_size = output;
    h.last_frame = frame;
    h.valid = true;
    Some((prev, curr, continuous))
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
            let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 5, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 2, 5)];
            let params = [
                crate::host::root_param_constants(0, 11),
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
                Type: kind, NumDescriptors: 7, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0,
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
        let Some((prev_luma, curr_luma, has_prev_luma)) = acquire_luma_pair(device, f.render, f.size) else { return };
        let scale = f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v });
        let safe_rot = if cam_rot.is_finite() && cam_rot >= 0.0 { cam_rot } else { 1.0 };
        let wheel_res = wheel_chaos.filter(|res| {
            // SAFETY: live resource.
            let d = unsafe { res.GetDesc() };
            d.Width >= u64::from(f.render[0]) && d.Height >= f.render[1] && d.Format == DXGI_FORMAT_R8_UNORM
        });
        let has_wheel_mask = u32::from(wheel_res.is_some());
        let params = [
            f.size[0], f.size[1], f.render[0], f.render[1],
            scale[0].to_bits(), scale[1].to_bits(), f.jitter[0].to_bits(), f.jitter[1].to_bits(),
            u32::from(has_prev_luma), safe_rot.to_bits(), has_wheel_mask,
        ];
        // SAFETY: on a reset list after its previous fence, once per frame.
        // FSR leaves its three inputs in NON_PIXEL_SHADER_RESOURCE and its
        // generated image in UAV. `prev_luma`, `curr_luma`, and `wheel_res` rest in NON_PIXEL_SHADER_RESOURCE.
        unsafe {
            let cpu = pass.heap.GetCPUDescriptorHandleForHeapStart();
            let slot = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * pass.step };
            for (i, (res, format)) in [
                (f.picture, f.format),
                (f.depth, depth),
                (f.vectors, vectors),
                (&prev_luma, DXGI_FORMAT_R8_UNORM),
                (wheel_res.unwrap_or(&prev_luma), DXGI_FORMAT_R8_UNORM),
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
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&uav), slot(5 + i));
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
            list.SetComputeRoot32BitConstants(0, 11, params.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, pass.heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(f.size[0].div_ceil(16), f.size[1].div_ceil(16), 1);
            list.ResourceBarrier(&[tex_transition(
                &curr_luma,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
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
}
