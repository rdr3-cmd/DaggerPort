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

    fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    fn len2(v: [f32; 2]) -> f32 {
        (v[0] * v[0] + v[1] * v[1]).sqrt()
    }

    fn sub2(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
        [a[0] - b[0], a[1] - b[1]]
    }

    fn dot2(a: [f32; 2], b: [f32; 2]) -> f32 {
        a[0] * b[0] + a[1] * b[1]
    }

    fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    struct SimScene {
        w: usize,
        h: usize,
        depth: Vec<f32>,
        mv: Vec<[f32; 2]>,
        normals: Vec<[f32; 3]>,
    }

    impl SimScene {
        fn new(w: usize, h: usize) -> Self {
            Self {
                w,
                h,
                depth: vec![0.005; w * h],
                mv: vec![[0.0, -40.0]; w * h],
                normals: vec![[0.0, 0.0, 1.0]; w * h], // flat ground default
            }
        }

        fn idx(&self, x: i32, y: i32) -> usize {
            let cx = x.clamp(0, self.w as i32 - 1) as usize;
            let cy = y.clamp(0, self.h as i32 - 1) as usize;
            cy * self.w + cx
        }

        fn is_flat_ground(&self, x: i32, y: i32) -> bool {
            self.normals[self.idx(x, y)][2] > 0.72
        }

        fn is_sloped_ground(&self, x: i32, y: i32) -> bool {
            self.normals[self.idx(x, y)][2] > 0.60
        }

        fn is_planar_vertical_panel(&self, x: i32, y: i32) -> bool {
            let nc = self.normals[self.idx(x, y)];
            if nc[2].abs() > 0.35 {
                return false;
            }
            for (dx, dy) in [(-5, 0), (5, 0), (0, -5), (0, 5)] {
                let nq = self.normals[self.idx(x + dx, y + dy)];
                if dot3(nc, nq) < 0.965 {
                    return false;
                }
            }
            true
        }

        /// Pixel-exact CPU mirror of `wheel_stabilizer.hlsl` v5 Pass 0 (`run_detect`).
        fn run_detect(&self) -> Vec<f32> {
            const MIN_WHEEL_Z: f32 = 0.00065;
            const MAX_WHEEL_Z: f32 = 0.45;
            const MAX_VALID_SPEED: f32 = 135.0;
            let mut out = vec![0.0_f32; self.w * self.h];
            let hi_x = self.w as i32 - 1;
            let hi_y = self.h as i32 - 1;

            for y in 0..self.h {
                for x in 0..self.w {
                    let p = y * self.w + x;
                    let z = self.depth[p];
                    if y * 5 < self.h || !(z > 0.0012 && z < MAX_WHEEL_Z) {
                        continue;
                    }
                    let v = self.mv[p];
                    let speed = len2(v);
                    if speed > MAX_VALID_SPEED {
                        continue;
                    }
                    let inv_z = 1.0 / z.max(1e-5);
                    let ix = x as i32;
                    let iy = y as i32;

                    let load = |dx: i32, dy: i32| {
                        let i = self.idx(ix + dx, iy + dy);
                        (self.depth[i], self.mv[i])
                    };
                    let ok = |dz: f32, dv: [f32; 2]| {
                        dz > MIN_WHEEL_Z && dz < MAX_WHEEL_Z && (dz - z).abs() * inv_z < 0.025 && len2(dv) <= MAX_VALID_SPEED
                    };
                    let (zl, vl) = load(-1, 0);
                    let (zr, vr) = load(1, 0);
                    let (zu, vu) = load(0, -1);
                    let (zd, vd) = load(0, 1);
                    let (ok_l, ok_r, ok_u, ok_d) = (ok(zl, vl), ok(zr, vr), ok(zu, vu), ok(zd, vd));

                    let curl = if ok_l && ok_r && ok_u && ok_d {
                        ((vr[1] - vl[1]) - (vd[0] - vu[0])).abs() * 0.5
                    } else {
                        0.0
                    };
                    let curl_score = smoothstep(1.10, 2.50, curl);

                    let mut jump1d = 0.0_f32;
                    if ok_l && ok_r {
                        jump1d = jump1d.max(len2(sub2(v, vl)).min(len2(sub2(v, vr))) + 0.5 * len2(sub2(vr, vl)));
                    }
                    if ok_u && ok_d {
                        jump1d = jump1d.max(len2(sub2(v, vu)).min(len2(sub2(v, vd))) + 0.5 * len2(sub2(vd, vu)));
                    }
                    let jump_thr = 4.2_f32.max(speed * 0.30);
                    let jump_score = smoothstep(jump_thr, jump_thr + 3.6, jump1d);

                    let mut v_sum = v;
                    let mut cnt = 1.0_f32;
                    let mut max_spd = speed;
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let (nz, nv) = load(dx, dy);
                            let nspd = len2(nv);
                            if ok(nz, nv) {
                                v_sum[0] += nv[0];
                                v_sum[1] += nv[1];
                                max_spd = max_spd.max(nspd);
                                cnt += 1.0;
                            }
                        }
                    }
                    let mut spread_score = 0.0_f32;
                    let mut mv_std = 0.0_f32;
                    if cnt >= 5.0 {
                        let v_mean = [v_sum[0] / cnt, v_sum[1] / cnt];
                        let d0 = sub2(v, v_mean);
                        let mut var_sum = dot2(d0, d0);
                        for dy in -1..=1 {
                            for dx in -1..=1 {
                                if dx == 0 && dy == 0 {
                                    continue;
                                }
                                let (nz, nv) = load(dx, dy);
                                if ok(nz, nv) {
                                    let dv = sub2(nv, v_mean);
                                    var_sum += dot2(dv, dv);
                                }
                            }
                        }
                        mv_std = (var_sum / cnt).sqrt();
                        spread_score = smoothstep(1.65, 4.00, mv_std)
                            * smoothstep(2.5_f32.max(max_spd * 0.16), 4.5_f32.max(max_spd * 0.30), mv_std);
                    }

                    if curl_score <= 0.0 && jump_score <= 0.0 && spread_score <= 0.0 && speed <= 1.8 {
                        continue;
                    }
                    if self.is_flat_ground(ix, iy) {
                        continue;
                    }
                    if self.is_sloped_ground(ix, iy)
                        && (self.is_sloped_ground(ix, iy + 4) || self.is_sloped_ground(ix, iy + 8))
                    {
                        let vb = if self.is_sloped_ground(ix, iy + 4) {
                            self.mv[self.idx(ix, iy + 4)]
                        } else {
                            self.mv[self.idx(ix, iy + 8)]
                        };
                        if len2(sub2(vb, v)) < 4.5_f32.max(speed * 0.28) {
                            continue;
                        }
                    }

                    let local_active = curl_score > 0.0 || jump_score > 0.0 || spread_score > 0.0;
                    let card_diff = if ok_l && ok_r && ok_u && ok_d {
                        len2(sub2(v, vl))
                            .max(len2(sub2(v, vr)))
                            .max(len2(sub2(v, vu)))
                            .max(len2(sub2(v, vd)))
                    } else {
                        0.0
                    };
                    let flat_panel = !local_active
                        && curl < 0.90
                        && mv_std < 1.35
                        && card_diff < 1.35
                        && self.is_planar_vertical_panel(ix, iy);

                    let mut body_shear = 0.0_f32;
                    if !flat_panel && (speed > 2.0 || local_active) {
                        let mut near_wheel_base = local_active || card_diff > 1.45;
                        if !near_wheel_base {
                            for dy in [12, 24, 38, 54] {
                                let bi = self.idx(ix, iy + dy);
                                let zb = self.depth[bi];
                                if zb > MIN_WHEEL_Z && zb < MAX_WHEEL_Z {
                                    let dz_b = (zb - z).abs() * inv_z;
                                    if self.is_sloped_ground(ix, iy + dy) && dz_b < 0.14 {
                                        near_wheel_base = true;
                                        break;
                                    }
                                    if dz_b < 0.065 && len2(sub2(self.mv[bi], v)) > 4.5_f32.max(speed * 0.35) {
                                        near_wheel_base = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if near_wheel_base {
                            const UP_OFFS: [(i32, i32); 16] = [
                                (0, -9), (0, -24), (0, -48), (-14, -14), (14, -14), (0, -36),
                                (0, -4), (0, -16), (0, -64), (-6, -6), (6, -6), (-24, -22),
                                (24, -22), (-32, -8), (32, -8), (-38, -16),
                            ];
                            let mut coarse_hint = local_active || card_diff > 1.35;
                            let mut limit = if coarse_hint { 16 } else { 6 };
                            for (i, &(ox, oy)) in UP_OFFS.iter().enumerate() {
                                if i == limit {
                                    if !coarse_hint {
                                        break;
                                    }
                                    limit = 16;
                                }
                                let (qx, qy) = (ix + ox, iy + oy);
                                if qx < 2 || qy < 2 || qx > hi_x - 2 || qy > hi_y - 2 {
                                    continue;
                                }
                                let qi = self.idx(qx, qy);
                                let zq = self.depth[qi];
                                if !(zq > 0.0012 && zq < MAX_WHEEL_Z && (zq - z).abs() * inv_z < 0.068) {
                                    continue;
                                }
                                let vq = self.mv[qi];
                                let spq = len2(vq);
                                if spq > 85.0 {
                                    continue;
                                }
                                let diff = len2(sub2(v, vq));
                                let shear_thr = 4.8_f32.max(spq * 0.32);
                                if diff > shear_thr * 0.78 {
                                    coarse_hint = true;
                                }
                                if !(diff > shear_thr && diff < 85.0) {
                                    continue;
                                }
                                let dy_spin = (v[1] - vq[1]).abs();
                                if !(dy_spin > 2.8 || (speed - spq).abs() > 3.2 || dot2(v, vq) < 0.0) {
                                    continue;
                                }
                                if self.is_flat_ground(qx, qy) {
                                    continue;
                                }
                                if !local_active && card_diff < 1.35 {
                                    let mx = (ix + qx) / 2;
                                    let my = (iy + qy) / 2;
                                    let mi = self.idx(mx, my);
                                    if (self.depth[mi] - z).abs() * inv_z < 0.075 {
                                        let vm = self.mv[mi];
                                        let mid_lin = [0.5 * (v[0] + vq[0]), 0.5 * (v[1] + vq[1])];
                                        if len2(sub2(vm, mid_lin)) < diff * 0.26 {
                                            continue;
                                        }
                                    }
                                }
                                let vql = self.mv[self.idx(qx - 2, qy)];
                                let vqr = self.mv[self.idx(qx + 2, qy)];
                                if len2(sub2(vqr, vql)) < 1.8 {
                                    body_shear = body_shear.max(smoothstep(shear_thr, shear_thr + 3.8, diff));
                                    if body_shear >= 0.95 {
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    out[p] = curl_score.max(jump_score).max(spread_score).max(body_shear).clamp(0.0, 1.0);
                }
            }
            out
        }
    }

    #[test]
    fn wheel_stabilizer_shader_compiles_cleanly() {
        use windows::core::s;
        let bytecode = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("wheel_stabilizer shader failed to compile: {e}"));
        assert!(bytecode.len() > 64);
    }

    #[test]
    fn sim_sprinting_turning_character_has_zero_wheel_false_positives() {
        // Reproduces snap_05 (Jason sprinting while orbiting camera, cam_rot=0.0315):
        // previously 37,042 px (9.92%) of Jason's torso/arms/legs were falsely classified as spinning wheels!
        let mut s = SimScene::new(240, 260);
        // Background road at z=0.008 (far behind Jason), flat normal.
        for i in 0..(s.w * s.h) {
            s.depth[i] = 0.008;
            s.mv[i] = [-28.0, -35.0];
            s.normals[i] = [0.0, 0.0, 1.0];
        }
        // Jason silhouette: x=80..160, y=55..235 at z=0.085 (close to camera, depth jump vs ground >> 14%).
        // Smooth turning + sprinting velocity ramp from head/shoulders (v=[-6, 0]) down to legs (v=[-14, 3]).
        for y in 55..235 {
            for x in 80..160 {
                let t = (y - 55) as f32 / 180.0;
                let idx = y * s.w + x;
                s.depth[idx] = 0.085;
                s.mv[idx] = [-6.0 - 8.0 * t, 3.0 * t];
                // Gently curved torso/jacket normal (facing camera)
                let nx = ((x as f32 - 120.0) / 55.0).clamp(-0.6, 0.6);
                let ny = (1.0 - nx * nx).sqrt();
                s.normals[idx] = [nx, ny, 0.10];
            }
        }
        let chaos = s.run_detect();
        let mut false_px = 0usize;
        for y in 55..235 {
            for x in 80..160 {
                if chaos[y * s.w + x] > 0.12 {
                    false_px += 1;
                }
            }
        }
        assert_eq!(false_px, 0, "sprinting/turning character must have 0 wheel false positives, got {false_px}");
    }

    #[test]
    fn sim_passing_box_truck_rejects_flat_wall_and_detects_real_spinning_wheel() {
        // Reproduces snap_12 (passing box truck with perspective MV gradient on cargo wall
        // PLUS a real 32x32 spinning tire tucked under its rear wheel arch touching the road).
        let mut s = SimScene::new(260, 240);
        // Highway road touching the truck bottom at z=0.020
        for y in 0..s.h {
            for x in 0..s.w {
                let idx = y * s.w + x;
                s.depth[idx] = 0.020;
                s.mv[idx] = [0.0, -55.0];
                s.normals[idx] = [0.0, 0.0, 1.0];
            }
        }
        // Tall box-truck cargo wall: x=40..210, y=55..175, flat vertical normal, smooth perspective MV ramp.
        for y in 55..175 {
            for x in 40..210 {
                let t = (y - 55) as f32 / 120.0;
                let idx = y * s.w + x;
                s.depth[idx] = 0.020;
                s.mv[idx] = [18.0 + 5.5 * t, -4.0 - 2.0 * t];
                s.normals[idx] = [0.0, 1.0, 0.0]; // planar vertical cargo wall
            }
        }
        // Real spinning rear wheel: center (125, 185), radius 16 (y=169..201), touching flat ground at y=201!
        let (cx, cy, r) = (125.0_f32, 185.0_f32, 16.0_f32);
        let body_v = [23.5_f32, -6.0_f32];
        let omega = 1.65_f32; // rad/frame rotational spin (tangential speed ~26 px at outer tread)
        for y in 169..=201 {
            for x in 109..=141 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist <= r {
                    let idx = y * s.w + x;
                    s.depth[idx] = 0.020;
                    // Rigid body MV + rotational tangential spin (-omega * dy, +omega * dx)
                    s.mv[idx] = [body_v[0] - omega * dy, body_v[1] + omega * dx];
                    // Curved sidewall / tread normal
                    let nx = (dx / r).clamp(-0.9, 0.9);
                    let nz = (-dy / r).clamp(-0.9, 0.9) * 0.5;
                    let ny = (1.0 - nx * nx - nz * nz).max(0.05).sqrt();
                    s.normals[idx] = [nx, ny, nz];
                }
            }
        }

        let chaos = s.run_detect();

        // 1) Flat cargo box wall (above wheel arch y=62..160): MUST have 0 false positives!
        let mut wall_false = 0usize;
        for y in 62..160 {
            for x in 48..202 {
                if chaos[y * s.w + x] > 0.12 {
                    wall_false += 1;
                }
            }
        }
        assert_eq!(wall_false, 0, "passing box-truck flat cargo wall must have 0 false positives, got {wall_false}");

        // 2) Real spinning wheel interior (radius 3..14): MUST be strongly detected (>85%)!
        let mut wheel_total = 0usize;
        let mut wheel_hits = 0usize;
        for y in 171..=199 {
            for x in 111..=139 {
                let dist = (((x as f32 - cx).powi(2)) + ((y as f32 - cy).powi(2))).sqrt();
                if (3.0..=14.0).contains(&dist) {
                    wheel_total += 1;
                    if chaos[y * s.w + x] > 0.40 {
                        wheel_hits += 1;
                    }
                }
            }
        }
        let hit_rate = wheel_hits as f32 / wheel_total.max(1) as f32;
        assert!(
            hit_rate > 0.85,
            "real spinning wheel detection rate too low: {:.1}% ({wheel_hits}/{wheel_total})",
            hit_rate * 100.0
        );

        // 3) Flat highway asphalt outside the wheel: 0 false positives!
        let mut road_false = 0usize;
        for y in 205..235 {
            for x in 20..240 {
                if chaos[y * s.w + x] > 0.05 {
                    road_false += 1;
                }
            }
        }
        assert_eq!(road_false, 0, "flat highway asphalt must have 0 false positives, got {road_false}");
    }
}
