//! Repair invalid HDR radiance and isolated black dropouts before DLSS.
//!
//! Read the title's SRV and give DLSS a separate image. A group barrier
//! cannot protect shared border pixels against another group's UAV writes.
//! Optional contact filtering shares that dispatch. The original image remains available
//! to other passes and is never modified by this filter.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

const GUIDED_VIEWS: u32 = 5;
const GROUP: u32 = 16;

static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicU32 = AtomicU32::new(0);

/// Whether pre-DLSS linear HDR sanitization is enabled (`DAGGER_HDR_SANITIZE`,
/// on by default).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "DAGGER_HDR_SANITIZE", "pre-DLSS linear HDR NaN/negative sanitizer")
        && !GIVEN_UP.load(Relaxed)
}

fn give_up(why: String) {
    if !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("pre-DLSS HDR sanitizer: off for this run: {why}");
    }
}

const SOURCE_COPY: &str = include_str!("hdr_repair.hlsl");
const SOURCE_GUIDED: &str = concat!("#define CONTACT_LIGHT 1\n", include_str!("hdr_repair.hlsl"));

#[derive(Clone, Copy)]
pub(crate) struct Guides<'a> {
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub scale: [f32; 2],
}

// Only bind formats with known channel and depth semantics. The basic
// repair pipeline remains independent of the guided PSO and its R8 UAV.
pub(crate) fn guide_formats(g: &Guides<'_>, render: [u32; 2]) -> Option<[DXGI_FORMAT; 2]> {
    let compatible = |res: &ID3D12Resource| {
        // SAFETY: held for the upscaler dispatch.
        let d = unsafe { res.GetDesc() };
        (d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.DepthOrArraySize == 1
            && d.SampleDesc.Count == 1 && d.Width >= u64::from(render[0]) && d.Height >= render[1]
            && d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0).then_some(d.Format)
    };
    let z = match compatible(g.depth)? {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        _ => return None,
    };
    let mv = match compatible(g.vectors)? {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16_SNORM => DXGI_FORMAT_R16G16_SNORM,
        _ => return None,
    };
    g.scale.iter().all(|v| v.is_finite()).then_some([z, mv])
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Contact { Off, Spatial, Motion }

fn contact() -> Contact {
    static MODE: OnceLock<Contact> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DAGGER_CONTACT_LIGHT").as_deref() {
        Ok("0" | "off") => Contact::Off,
        Ok("spatial") => Contact::Spatial,
        _ => Contact::Motion,
    })
}

static CONTACT_FAILED: AtomicBool = AtomicBool::new(false);

fn contact_failed(why: String) {
    if !CONTACT_FAILED.swap(true, Relaxed) {
        tracing::warn!("contact lighting unavailable, keeping standard HDR repair: {why}");
    }
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    busy_pairs: AtomicU32,
    root_copy: ID3D12RootSignature,
    pso_copy: ID3D12PipelineState,
    scratch: Mutex<Option<ID3D12Resource>>,
    bias: Mutex<Option<ID3D12Resource>>,
    guided: bool,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device, guided: bool, compute: bool) -> Option<&'static Pass> {
    static PASSES: [OnceLock<Option<Pass>>; 4] = [const { OnceLock::new() }; 4];
    PASSES[usize::from(compute) * 2 + usize::from(guided)].get_or_init(|| {
        Pass::new(device, guided).map_err(|e| {
            let why = format!("its pipeline ({e})");
            if guided { contact_failed(why) } else { give_up(why) }
        }).ok()
    }).as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device, guided: bool) -> windows::core::Result<Pass> {
        use windows::core::s;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let srv_uav = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: if guided { 3 } else { 1 },
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: if guided { 2 } else { 1 },
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: if guided { 3 } else { 1 },
            },
        ];
        let make_pso = |ranges: &[D3D12_DESCRIPTOR_RANGE], src: &str| -> windows::core::Result<(ID3D12RootSignature, ID3D12PipelineState)> {
            let params = [
                crate::host::root_param_constants(0, if guided { 6 } else { 3 }),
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
            let desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            };
            let baked: &[u8] = if guided {
                include_bytes!(concat!(env!("OUT_DIR"), "/hdr_contact.cso"))
            } else {
                include_bytes!(concat!(env!("OUT_DIR"), "/hdr_repair.cso"))
            };
            let code = if baked.is_empty() {
                crate::host::compile(src, s!("main"), s!("cs_5_1"))?
            } else {
                baked.to_vec()
            };
            // SAFETY: live stack descriptors; plain D3D12 root signature + compute PSO creation.
            unsafe {
                let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
                D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
                let blob = blob.ok_or_else(windows::core::Error::empty)?;
                let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
                let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
                let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })?;
                Ok((root, pso))
            }
        };
        let (root_copy, pso_copy) = make_pso(&srv_uav, if guided { SOURCE_GUIDED } else { SOURCE_COPY })?;
        // SAFETY: plain shader-visible descriptor heap creation.
        unsafe {
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: u32::BITS * if guided { GUIDED_VIEWS } else { 2 },
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                busy_pairs: AtomicU32::new(0),
                root_copy,
                pso_copy,
                scratch: Mutex::new(None),
                bias: Mutex::new(None),
                guided,
            })
        }
    }

    fn scratch(&self, device: &ID3D12Device, width: u64, height: u32, format: DXGI_FORMAT) -> Option<ID3D12Resource> {
        let slot = if format == DXGI_FORMAT_R8_UNORM { &self.bias } else { &self.scratch };
        let mut scratch = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = scratch.as_ref() {
            // SAFETY: live D3D12 resource.
            let d = unsafe { s.GetDesc() };
            if (d.Width, d.Height, d.Format) == (width, height, format) {
                return Some(s.clone());
            }
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        let rest_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        // SAFETY: plain committed texture creation resting in SHADER_RESOURCE layout.
        let result = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, rest_state, None, &mut made)
        };
        match (result, made) {
            (Ok(()), Some(t)) => {
                crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &t);
                *scratch = Some(t.clone());
                Some(t)
            }
            (result, _) => {
                let why = format!("a scratch texture ({width}x{height}: {result:?})");
                if self.guided { contact_failed(why) } else { give_up(why) }
                None
            }
        }
    }
}

fn srv_load_and_uav_store(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: plain feature support query into a struct of matching size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

pub(crate) struct Repaired {
    pub color: ID3D12Resource,
    pub bias: Option<ID3D12Resource>,
}

/// Sanitizes the `render[0] x render[1]` region of `color_res` right before
/// DLSS evaluates when `hdr` is true.
///
/// Returns the sanitized SRV, or None to use the original DLSS input.
pub(crate) fn sanitize_dlss_input(
    list: &HostList,
    state: &mut crate::draw::State,
    color_res: &ID3D12Resource,
    render: [u32; 2],
    hdr: bool,
    guides: Option<Guides<'_>>,
) -> Option<Repaired> {
    if !hdr || !enabled() || render[0] == 0 || render[1] == 0 {
        return None;
    }
    let host = crate::host::host()?;
    let device = &host.device;
    // SAFETY: live D3D12 resource.
    let desc = unsafe { color_res.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0
        || desc.SampleDesc.Count != 1
        || desc.Width < u64::from(render[0])
        || desc.Height < render[1]
    {
        return None;
    }
    let (w, h) = (render[0], render[1]);
    let groups = (w.div_ceil(GROUP), h.div_ceil(GROUP));

    // Only reinterpret a typeless texture when its component layout is known.
    let out_fmt = match desc.Format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R11G11B10_FLOAT | DXGI_FORMAT_R32G32B32A32_FLOAT => desc.Format,
        _ => return None,
    };
    static FP16_SUPPORTED: OnceLock<bool> = OnceLock::new();
    let supported = if out_fmt == DXGI_FORMAT_R16G16B16A16_FLOAT {
        *FP16_SUPPORTED.get_or_init(|| srv_load_and_uav_store(device, out_fmt))
    } else {
        srv_load_and_uav_store(device, out_fmt)
    };
    if !supported {
        return None;
    }
    let mode = contact();
    let guided = guides.as_ref().and_then(|g| {
        if mode == Contact::Off || CONTACT_FAILED.load(Relaxed) { return None; }
        let Some(formats) = guide_formats(g, render) else {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Relaxed) {
                // SAFETY: both resources are live inputs to DLSS.
                let (z, mv) = unsafe { (g.depth.GetDesc(), g.vectors.GetDesc()) };
                tracing::warn!(depth = z.Format.0, vectors = mv.Format.0, "contact lighting: incompatible guides");
            }
            return None;
        };
        static R8_OK: OnceLock<bool> = OnceLock::new();
        if !*R8_OK.get_or_init(|| srv_load_and_uav_store(device, DXGI_FORMAT_R8_UNORM)) {
            contact_failed("R8 UAV not supported".into());
            return None;
        }
        let effect = pass(device, true, list.compute)?;
        let mask = effect.scratch(device, u64::from(w), h, DXGI_FORMAT_R8_UNORM)?;
        let color = effect.scratch(device, u64::from(w), h, out_fmt)?;
        Some((effect, color, Some((g, formats, mask))))
    });
    let (pass, scratch, extra) = match guided {
        Some(ready) => ready,
        None => {
            let basic = pass(device, false, list.compute)?;
            (basic, basic.scratch(device, u64::from(w), h, out_fmt)?, None)
        }
    };
    // The pair allocator returns twice the lease index. A guided lease
    // owns five consecutive descriptors in its own heap until list reset.
    let lease = list.claim_view_pair(&pass.busy_pairs)? / 2;
    let slot = lease * if pass.guided { GUIDED_VIEWS } else { 2 };
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
    let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: out_fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: out_fmt,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    let [to_uav, to_srv] = crate::barriers::srv_to_uav_around(&scratch);
    let mask_barriers = extra.as_ref().map(|(_, _, mask)| crate::barriers::srv_to_uav_around(mask));
    let motion = extra.is_some() && mode == Contact::Motion;
    let mut params = [w, h, u32::from(crate::shadowfix::limit_glints()), u32::from(motion), 0, 0];
    list.note_gpu_work();
    crate::cardzones::own(list, "layer: pre-DLSS HDR sanitize");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("pre-DLSS HDR sanitize copy (ours) {w}x{h}"));
    let l = &list.list;
    // SAFETY: open host list, valid ring descriptor slots, `color_res` already in SRV state for DLSS,
    // `scratch` transitioned SHADER_RESOURCE -> UAV -> SHADER_RESOURCE.
    unsafe {
        device.CreateShaderResourceView(color_res, Some(&srv_desc), cpu(0));
        crate::shows::wrote(cpu(0), Some(color_res), "as pre-DLSS HDR sanitizer SRV");
        let dst = if pass.guided { 3 } else { 1 };
        device.CreateUnorderedAccessView(&scratch, None::<&ID3D12Resource>, Some(&uav_desc), cpu(dst));
        crate::shows::wrote(cpu(dst), Some(&scratch), "as pre-DLSS HDR sanitizer scratch UAV");
        if let Some((g, formats, mask)) = &extra {
            for (i, resource) in [g.depth, g.vectors].into_iter().enumerate() {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: formats[i], ..srv_desc };
                device.CreateShaderResourceView(resource, Some(&desc), cpu(i as u32 + 1));
                crate::shows::wrote(cpu(i as u32 + 1), Some(resource), "as contact lighting guide");
                list.keep(resource);
                params[4 + i] = (if g.scale[i] == 0.0 { 1.0 } else { g.scale[i] }).to_bits();
            }
            let mask_view = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R8_UNORM, ..uav_desc };
            device.CreateUnorderedAccessView(mask, None::<&ID3D12Resource>, Some(&mask_view), cpu(4));
            crate::shows::wrote(cpu(4), Some(mask), "as contact lighting bias mask");
            list.keep(mask);
        }
        if let Some([before, _]) = mask_barriers {
            crate::barriers::record_textures7(&list.list7, &[to_uav, before]);
        } else {
            crate::barriers::record_textures7(&list.list7, &[to_uav]);
        }
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root_copy);
        l.SetPipelineState(&pass.pso_copy);
        l.SetComputeRootDescriptorTable(
            1,
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) },
        );
        l.SetComputeRoot32BitConstants(0, if pass.guided { 6 } else { 3 }, params.as_ptr().cast(), 0);
        l.Dispatch(groups.0, groups.1, 1);
        if let Some([_, after]) = mask_barriers {
            crate::barriers::record_textures7(&list.list7, &[to_srv, after]);
        } else {
            crate::barriers::record_textures7(&list.list7, &[to_srv]);
        }
    }
    list.keep(color_res);
    list.keep(&scratch);
    state.after_foreign(list);
    if RUNS.fetch_add(1, Relaxed) == 0 {
        tracing::info!(width = w, height = h, format = out_fmt.0, mode = "scratch-copy", "pre-DLSS HDR sanitizer: first run");
    }
    if let Some((g, formats, _)) = &extra {
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        if !ACTIVE.swap(true, Relaxed) {
            tracing::info!(?mode, width = w, height = h, depth = formats[0].0, vectors = formats[1].0,
                scale = ?g.scale, "contact lighting: guided HDR pass active");
        }
    }
    Some(Repaired { color: scratch, bias: extra.and_then(|(_, _, mask)| motion.then_some(mask)) })
}

#[cfg(test)]
mod tests {
    use super::{SOURCE_COPY, SOURCE_GUIDED};

    #[test]
    fn hdrfix_shader_compiles_cleanly_and_constant_matches_65000() {
        use windows::core::s;
        assert_eq!(65000.0f32.to_bits(), 0x477D_E800);
        let copy = crate::host::compile(SOURCE_COPY, s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("hdrfix SOURCE_COPY failed to compile: {e}"));
        assert!(copy.len() > 64);
        let guided = crate::host::compile(SOURCE_GUIDED, s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("hdrfix SOURCE_GUIDED failed to compile: {e}"));
        assert!(guided.len() > 64);
    }
}
