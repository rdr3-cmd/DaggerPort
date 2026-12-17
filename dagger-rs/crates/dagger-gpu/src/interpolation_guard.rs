//! Correct background pull-through in a successful FSR 2x interpolation.
//! Each presenting list owns its descriptors until its fence has completed.
use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::fsrfg::Frame;
use crate::hdrfix::{Guides, guide_formats};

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
            let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 3, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 3)];
            let params = [
                crate::host::root_param_constants(0, 8),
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
                Type: kind, NumDescriptors: 4, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0,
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
    pub(crate) fn record(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList, f: &Frame<'_>) {
        static ON: OnceLock<bool> = OnceLock::new();
        if f.reset || !crate::perf_flags::env_bool(&ON, "DAGGER_FG_GUARD", "FSR interpolation guard") {
            return;
        }
        let guides = Guides { depth: f.depth, vectors: f.vectors, scale: f.vectors_scale };
        let formats = guide_formats(&guides, f.render);
        static SUPPORTED: OnceLock<bool> = OnceLock::new();
        if f.format != DXGI_FORMAT_R8G8B8A8_UNORM || !*SUPPORTED.get_or_init(|| supported(device))
            || formats.is_none() || f.render.contains(&0) || f.size.contains(&0)
            || !f.jitter.iter().all(|v| v.is_finite() && v.abs() <= 1.0)
        {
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
        let scale = f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v });
        let params = [f.size[0], f.size[1], f.render[0], f.render[1],
            scale[0].to_bits(), scale[1].to_bits(), f.jitter[0].to_bits(), f.jitter[1].to_bits()];
        // SAFETY: on a reset list after its previous fence, once per frame.
        // FSR leaves its three inputs in NON_PIXEL_SHADER_RESOURCE and its
        // generated image in UAV. The caller transitions it for presentation.
        unsafe {
            let cpu = pass.heap.GetCPUDescriptorHandleForHeapStart();
            let slot = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * pass.step };
            for (i, (res, format)) in [(f.picture, f.format), (f.depth, depth), (f.vectors, vectors)].into_iter().enumerate() {
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(res, Some(&srv), slot(i));
            }
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: f.format, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            device.CreateUnorderedAccessView(f.output, None::<&ID3D12Resource>, Some(&uav), slot(3));
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: ManuallyDrop::new(std::mem::transmute_copy(f.output)),
                    }),
                },
            }]);
            list.SetDescriptorHeaps(&[Some(pass.heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            list.SetComputeRoot32BitConstants(0, 8, params.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, pass.heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(f.size[0].div_ceil(16), f.size[1].div_ceil(16), 1);
        }
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        if !ACTIVE.swap(true, Relaxed) {
            tracing::info!(render = ?f.render, output = ?f.size, ?scale, "FSR interpolation guard: active");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn interpolation_guard_shader_compiles_cleanly() {
        use windows::core::s;
        let bytecode = crate::host::compile(include_str!("interpolation_guard.hlsl"), s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("interpolation_guard shader failed to compile: {e}"));
        assert!(bytecode.len() > 64);
    }
}
