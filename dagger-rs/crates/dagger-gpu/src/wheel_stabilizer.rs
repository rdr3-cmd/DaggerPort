//! Dagger Wheel Motion Stabilizer Engine:
//! Detects spinning vehicle wheels/tires (high-curl or high-shear rotational motion
//! vectors) and stabilizes them to their own rigid vehicle body velocity before
//! SVGF denoising, DLSS Super Resolution, and FSR 3.1 Frame Generation.
//!
//! Controlled by `DAGGER_WHEEL_STABILIZE` (on by default; set `0` or `off` to disable).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::hdrfix::{Guides, guide_formats};
use crate::host::HostList;

const GROUP: u32 = 16;
const SRVS_PER_SLOT: u32 = 4;
const UAVS_PER_SLOT: u32 = 2;
const VIEWS_PER_PASS: u32 = SRVS_PER_SLOT + UAVS_PER_SLOT; // 6
const PASSES_PER_FRAME: u32 = 2;
const VIEWS_PER_LEASE: u32 = VIEWS_PER_PASS * PASSES_PER_FRAME; // 12
const FRESH_FRAMES: u64 = 4;

static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicU32 = AtomicU32::new(0);
static NORMALS_LOGGED: AtomicBool = AtomicBool::new(false);

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "DAGGER_WHEEL_STABILIZE", "spinning wheel motion stabilizer")
        && !GIVEN_UP.load(Relaxed)
}

/// Pre-compiles the wheel stabilizer compute PSO during startup loading.
pub(crate) fn warmup(device: &ID3D12Device) {
    if enabled() {
        let _ = pass(device, false);
    }
}

fn give_up(why: String) {
    if !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("wheel motion stabilizer: off for this run: {why}");
    }
}

const SOURCE: &str = include_str!("wheel_stabilizer.hlsl");

struct Textures {
    width: u32,
    height: u32,
    mv_fmt: DXGI_FORMAT,
    chaos: ID3D12Resource,
    out_mv: ID3D12Resource,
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
    pso: ID3D12PipelineState,
    textures: Mutex<Option<Textures>>,
}

// SAFETY: D3D12 interfaces are free-threaded; mutable state is protected by `textures`.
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
    // SAFETY: plain default-heap UAV texture resting in shader-read state.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, rest, None, &mut made)?;
    }
    let tex = made.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &tex);
    Ok(tex)
}

fn uav_store_ok(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: plain query.
    let ok = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    ok.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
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
            crate::host::root_param_constants(0, 8),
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
        let baked = include_bytes!(concat!(env!("OUT_DIR"), "/wheel_stabilizer.cso"));
        let code = if baked.is_empty() {
            crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))?
        } else {
            baked.to_vec()
        };
        // SAFETY: live root signature, bytecode, and descriptor heap creation.
        unsafe {
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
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
                pso,
                textures: Mutex::new(None),
            })
        }
    }

    fn acquire(&self, device: &ID3D12Device, w: u32, h: u32, mv_fmt: DXGI_FORMAT) -> Option<(ID3D12Resource, ID3D12Resource)> {
        let mut guard = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        let need_alloc = guard
            .as_ref()
            .is_none_or(|t| t.width != w || t.height != h || t.mv_fmt != mv_fmt);
        if need_alloc {
            let make = || -> windows::core::Result<Textures> {
                Ok(Textures {
                    width: w,
                    height: h,
                    mv_fmt,
                    chaos: make_tex(device, w, h, DXGI_FORMAT_R8_UNORM)?,
                    out_mv: make_tex(device, w, h, mv_fmt)?,
                })
            };
            match make() {
                Ok(t) => {
                    if let Some(old) = guard.replace(t) {
                        crate::host::drop_later(old);
                    }
                }
                Err(e) => {
                    give_up(format!("texture allocation failed ({w}x{h}: {e})"));
                    return None;
                }
            }
        }
        let t = guard.as_ref()?;
        Some((t.chaos.clone(), t.out_mv.clone()))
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

/// Output of [`stabilize`]: stabilized render-resolution motion vectors AND
/// the per-pixel spinning-wheel chaos mask (`R8_UNORM`, both resting in SRV state)
/// so SVGF can apply dedicated spinning-wheel anti-static denoising at zero extra VRAM.
pub(crate) struct Stabilized {
    pub mv: ID3D12Resource,
    pub chaos: ID3D12Resource,
}

/// Stabilizes spinning-wheel rotational motion vectors into a new render-resolution
/// motion vector texture (left in SRV state) for SVGF, DLSS, and FSR 3.1 FG.
/// Returns `None` if disabled or inputs are incompatible.
pub(crate) fn stabilize(
    list: &HostList,
    state: &mut crate::draw::State,
    guides: Guides<'_>,
    render: [u32; 2],
) -> Option<Stabilized> {
    if !enabled() || render[0] == 0 || render[1] == 0 {
        return None;
    }
    let [depth_fmt, mv_fmt] = guide_formats(&guides, render)?;
    // Only write into standard 2-channel MV formats (`RG16F`, `RG32F`, `RG16_SNORM`).
    if !matches!(mv_fmt, DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R16G16_SNORM) {
        return None;
    }
    let host = crate::host::host()?;
    let device = &host.device;
    if !uav_store_ok(device, mv_fmt) || !uav_store_ok(device, DXGI_FORMAT_R8_UNORM) {
        return None;
    }
    let (w, h) = (render[0], render[1]);
    let pass = pass(device, list.compute)?;
    let (chaos, out_mv) = pass.acquire(device, w, h, mv_fmt)?;

    // Flush the current command list's G-buffer tracking before reading normals
    // (same as `svgf::denoise`) so flat-road immunity is active from frame 1.
    state.flush_gbuffer();

    // Optional live G-buffer world normals for flat-road immunity.
    let gbuf_normals = (|| -> Option<(ID3D12Resource, DXGI_FORMAT, crate::resource::Held)> {
        let map = crate::rr::map()?.ok()?;
        let bound = crate::rr::gbuffer::latest_for(render)?;
        let now = crate::queue::presented() + 1;
        if now.saturating_sub(bound.frame) > FRESH_FRAMES {
            return None;
        }
        let &addr = bound.slots.get(map.normals)?;
        let held = crate::resource::held_texture(addr)?;
        let tex = crate::dlss::input_resource(list, held.get())?.clone();
        // SAFETY: live resource.
        let desc = unsafe { tex.GetDesc() };
        if desc.Width < u64::from(w) || desc.Height < h {
            return None;
        }
        let fmt = if crate::rr::typeless(desc.Format.0 as u32) {
            DXGI_FORMAT(map.pass[map.normals] as i32)
        } else {
            desc.Format
        };
        Some((tex, fmt, held))
    })();

    let lease = list.claim_view_pair(&pass.busy_pairs)? / 2;
    let base_slot = lease * VIEWS_PER_LEASE;
    let cpu = |pass_idx: u32, reg: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: pass.cpu + ((base_slot + pass_idx * VIEWS_PER_PASS + reg) * pass.step) as usize,
    };
    let gpu = |pass_idx: u32| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: pass.gpu + u64::from((base_slot + pass_idx * VIEWS_PER_PASS) * pass.step),
    };

    let scale = guides.scale.map(|v| if v == 0.0 { 1.0 } else { v });
    let inv_scale = scale.map(|v| 1.0 / v);
    let has_normals = u32::from(gbuf_normals.is_some());
    let groups = (w.div_ceil(GROUP), h.div_ceil(GROUP));

    let [chaos_uav, chaos_srv] = crate::barriers::srv_to_uav_around(&chaos);
    let [mv_uav, mv_srv] = crate::barriers::srv_to_uav_around(&out_mv);

    list.note_gpu_work();
    crate::cardzones::own(list, "layer: wheel motion stabilizer");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("wheel motion stabilizer (ours) {w}x{h}"));

    let l = &list.list;
    // SAFETY: open host list, valid descriptors in leased slot, resources in SRV state,
    // internal targets bracketed SRV -> UAV -> SRV.
    unsafe {
        // Pass 0 descriptors: depth, raw_mv, optional normals -> chaos_out
        device.CreateShaderResourceView(guides.depth, Some(&srv_desc(depth_fmt)), cpu(0, 0));
        device.CreateShaderResourceView(guides.vectors, Some(&srv_desc(mv_fmt)), cpu(0, 1));
        if let Some((ref ntex, nfmt, _)) = gbuf_normals {
            device.CreateShaderResourceView(ntex, Some(&srv_desc(nfmt)), cpu(0, 2));
        } else {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(DXGI_FORMAT_R8G8B8A8_UNORM)), cpu(0, 2));
        }
        device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(DXGI_FORMAT_R8_UNORM)), cpu(0, 3));
        device.CreateUnorderedAccessView(&chaos, None::<&ID3D12Resource>, Some(&uav_desc(DXGI_FORMAT_R8_UNORM)), cpu(0, 4));
        device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&uav_desc(mv_fmt)), cpu(0, 5));

        // Pass 1 descriptors: depth, raw_mv, optional normals, chaos -> mv_out
        device.CreateShaderResourceView(guides.depth, Some(&srv_desc(depth_fmt)), cpu(1, 0));
        device.CreateShaderResourceView(guides.vectors, Some(&srv_desc(mv_fmt)), cpu(1, 1));
        if let Some((ref ntex, nfmt, _)) = gbuf_normals {
            device.CreateShaderResourceView(ntex, Some(&srv_desc(nfmt)), cpu(1, 2));
        } else {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv_desc(DXGI_FORMAT_R8G8B8A8_UNORM)), cpu(1, 2));
        }
        device.CreateShaderResourceView(&chaos, Some(&srv_desc(DXGI_FORMAT_R8_UNORM)), cpu(1, 3));
        device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&uav_desc(DXGI_FORMAT_R8_UNORM)), cpu(1, 4));
        device.CreateUnorderedAccessView(&out_mv, None::<&ID3D12Resource>, Some(&uav_desc(mv_fmt)), cpu(1, 5));

        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(&pass.pso);

        // Pass 0
        crate::barriers::record_textures7(&list.list7, &[chaos_uav]);
        let p0 = [
            w, h, 0u32, has_normals,
            scale[0].to_bits(), scale[1].to_bits(),
            inv_scale[0].to_bits(), inv_scale[1].to_bits(),
        ];
        l.SetComputeRoot32BitConstants(0, 8, p0.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, gpu(0));
        l.Dispatch(groups.0, groups.1, 1);

        // Pass 1
        crate::barriers::record_textures7(&list.list7, &[chaos_srv, mv_uav]);
        let p1 = [
            w, h, 1u32, has_normals,
            scale[0].to_bits(), scale[1].to_bits(),
            inv_scale[0].to_bits(), inv_scale[1].to_bits(),
        ];
        l.SetComputeRoot32BitConstants(0, 8, p1.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, gpu(1));
        l.Dispatch(groups.0, groups.1, 1);

        // Leave out_mv ready for SVGF, DLSS, and FSR 3.1 FG reads.
        crate::barriers::record_textures7(&list.list7, &[mv_srv]);
    }

    list.keep(guides.depth);
    list.keep(guides.vectors);
    list.keep(&chaos);
    list.keep(&out_mv);
    if let Some((ntex, _, held)) = gbuf_normals {
        list.keep(&ntex);
        list.hold(Box::new(held));
    }
    state.after_foreign(list);

    if RUNS.fetch_add(1, Relaxed) == 0 {
        if has_normals != 0 {
            NORMALS_LOGGED.store(true, Relaxed);
        }
        tracing::info!(
            width = w,
            height = h,
            mv_fmt = mv_fmt.0,
            normals_guided = has_normals != 0,
            "wheel motion stabilizer: active (stabilizing spinning wheel MVs for SVGF, DLSS, and FSR FG)"
        );
    } else if has_normals != 0 && !NORMALS_LOGGED.swap(true, Relaxed) {
        tracing::info!(
            width = w,
            height = h,
            "wheel motion stabilizer: G-buffer normals attached (flat-road immunity active)"
        );
    }
    Some(Stabilized { mv: out_mv, chaos })
}

#[cfg(test)]
mod tests {
    use super::SOURCE;

    #[test]
    fn wheel_stabilizer_shader_compiles_cleanly() {
        use windows::core::s;
        let bytecode = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("wheel_stabilizer shader failed to compile: {e}"));
        assert!(bytecode.len() > 64);
    }
}
