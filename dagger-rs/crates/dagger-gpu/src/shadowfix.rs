//! Dagger: the sun's shadow mask, smoothed where it is noise.
//!
//! The title writes the sun's shadow at render size into an R8 mask (one
//! stochastic sample a pixel in the penumbrae: each pixel all lit or all
//! shadowed) and leaves the smoothing to its temporal filters. Under the
//! upscaler at render sizes this low the grain stays visible (under cars,
//! on people). The mask's first reader is the tile classifier
//! [`READER`] (its view at table 0 + [`READER_VIEW`]); that names the mask
//! ([`note`]). In each later frame, where the title's barriers take the mask
//! from UNORDERED_ACCESS to SHADER_RESOURCE (written, about to be read),
//! two compute passes of ours run first ([`before_barriers`]), in the
//! layout the title left it in:
//!
//! 1. Measure local reversals, protect continuous edges and repair islands.
//! 2. Filter the immutable snapshot using local visibility estimates. Only
//!    stable, noisy pixels can reuse a bounded amount of previous visibility.
//!
//! `DAGGER_SHADOW_DENOISE=0` turns it off. Spatial skips history. Classic
//! uses the original filter and is also the fallback on unsupported devices.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;
use crate::resource::HostTexture;

/// The tile classifier that reads the mask first.
pub(crate) const READER: &str = "5741294cf872ffb9";
/// The mask's view in the reader's table 0, in dwords.
pub(crate) const READER_VIEW: u32 = 760;

const VIEWS: u32 = 2 * u32::BITS;
const CLASSIC_GROUP: u32 = 8;
const RESOLVE_GROUP: u32 = 16;

static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicU32 = AtomicU32::new(0);
static HISTORY_PAIRS: AtomicU32 = AtomicU32::new(0);
static FALLBACK: AtomicBool = AtomicBool::new(false);
static RESET_PENDING: AtomicBool = AtomicBool::new(false);
static MASK: Mutex<Option<Weak<HostTexture>>> = Mutex::new(None);

/// Invalidates temporal sun-shadow history on the next frame (e.g. swapchain resize).
pub(crate) fn reset() {
    RESET_PENDING.store(true, Relaxed);
}

thread_local! {
    static RAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Classic,
    Spatial,
    Temporal,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("DAGGER_SHADOW_DENOISE").unwrap_or_default();
        let mode = match value.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" => Mode::Off,
            "classic" => Mode::Classic,
            "spatial" => Mode::Spatial,
            "temporal" => Mode::Temporal,
            _ if std::env::var_os("DAGGER_SHADOW_DENOISE_RADIUS").is_some() => Mode::Classic,
            _ => Mode::Temporal,
        };
        tracing::info!(?mode, "shadow mask smoothing (DAGGER_SHADOW_DENOISE)");
        mode
    })
}

pub(crate) fn enabled() -> bool {
    mode() != Mode::Off && !GIVEN_UP.load(Relaxed)
}

/// Pre-compiles the temporal shadow denoiser compute PSO during startup loading.
pub(crate) fn warmup(device: &ID3D12Device) {
    if enabled() {
        let adaptive = matches!(mode(), Mode::Temporal | Mode::Spatial);
        let _ = pass(device, false, adaptive);
    }
}

/// Optional radiance protection, after lighting and before DLSS. Preserve
/// the old HDR path with the classic filter or if the adaptive pass failed.
pub(crate) fn limit_glints() -> bool {
    static GLINTS: OnceLock<bool> = OnceLock::new();
    matches!(mode(), Mode::Temporal | Mode::Spatial)
        && !GIVEN_UP.load(Relaxed) && !FALLBACK.load(Relaxed)
        && RUNS.load(Relaxed) > 0
        && *GLINTS.get_or_init(|| std::env::var("DAGGER_SHADOW_GLINTS").as_deref() != Ok("0"))
}

fn give_up(why: String) {
    if !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("shadow mask smoothing: off for this run: {why}");
    }
}

/// The blur's radius in render pixels (`DAGGER_SHADOW_DENOISE_RADIUS`, 1 to
/// 6, default 4).
fn radius() -> u32 {
    static R: OnceLock<u32> = OnceLock::new();
    *R.get_or_init(|| {
        std::env::var("DAGGER_SHADOW_DENOISE_RADIUS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4).clamp(1, 6)
    })
}

/// The reader's view names the mask (a title texture).
pub(crate) fn note(title_texture: usize) {
    let Some(copy) = crate::resource::host_copy(title_texture as crate::object::This) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { copy.texture.GetDesc() };
    if desc.Format != DXGI_FORMAT_R8_UNORM
        || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.MipLevels != 1
        || desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0
    {
        return;
    }
    let mut mask = MASK.lock().unwrap_or_else(|e| e.into_inner());
    let same = mask.as_ref().and_then(Weak::upgrade).is_some_and(|m| Arc::ptr_eq(&m, &copy));
    if !same {
        tracing::info!(width = desc.Width, height = desc.Height, "shadow mask smoothing: the sun's shadow mask found");
        *mask = Some(Arc::downgrade(&copy));
    }
}

/// Whether passes of ours were recorded since the last call on this thread
/// (the title's bound state is then to be set again).
pub(crate) fn take_ran() -> bool {
    RAN.with(|r| r.replace(false))
}

/// Before a title barrier call: where it takes the mask from
/// UNORDERED_ACCESS to SHADER_RESOURCE, the passes run on it.
pub(crate) fn before_barriers(list: &HostList, entries: impl Iterator<Item = ([u32; 2], u32, Arc<HostTexture>)>) {
    if !enabled() {
        return;
    }
    let Some(mask) = MASK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(Weak::upgrade) else { return };
    for (layout, sync_before, copy) in entries {
        // The host's side of the title's SHADER_RESOURCE is GENERIC_READ
        // (`crate::barriers` `side`); either, or the direct queue's.
        let to_read = matches!(layout[1], LAYOUT_GENERIC_READ | LAYOUT_SHADER_RESOURCE | LAYOUT_DIRECT_GENERIC_READ);
        if layout[0] == crate::barriers::LAYOUT_UNORDERED_ACCESS && to_read && Arc::ptr_eq(&copy, &mask) {
            record(list, &copy, sync_before);
            return;
        }
    }
}

const LAYOUT_GENERIC_READ: u32 = 1;
const LAYOUT_SHADER_RESOURCE: u32 = 6;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;

const SOURCE: &str = r#"
cbuffer Params : register(b0) { uint g_w; uint g_h; uint g_pass; int g_radius; };
RWTexture2D<unorm float> g_mask : register(u0);
RWTexture2D<float> g_tmp : register(u1);

static const float W4[9] = {
    0.13533528, 0.32465247, 0.60653066, 0.88249690, 1.0,
    0.88249690, 0.60653066, 0.32465247, 0.13533528
};

groupshared float s_tile[16][16];
groupshared float s_rows[16][8];
groupshared uint s_any_noise;

// Flags are exact integer offsets. Strip both before any averaging.
float unpack_mask(float v) { return v >= 4.0 ? v - 4.0 : (v >= 2.0 ? v - 2.0 : v); }
float m(int2 p) { return g_mask[clamp(p, int2(0, 0), int2((int)g_w - 1, (int)g_h - 1))]; }
float t(int2 p) { return g_tmp[clamp(p, int2(0, 0), int2((int)g_w - 1, (int)g_h - 1))]; }

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID, uint3 gid : SV_GroupID) {
    uint flat = gtid.y * 8u + gtid.x;
    int2 origin = int2(gid.xy) * 8;
    int2 p = int2(id.xy);

    if (g_pass == 0u) {
        // Cooperatively load the 10x10 neighborhood (8x8 group + 1px border)
        // into shared memory: 100 coalesced loads instead of 576 uncached loads.
        [unroll] for (uint k = 0u; k < 2u; k++) {
            uint idx = flat + k * 64u;
            if (idx < 100u) {
                uint ly = idx / 10u;
                uint lx = idx - ly * 10u;
                s_tile[ly][lx] = m(origin + int2((int)lx - 1, (int)ly - 1));
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (id.x >= g_w || id.y >= g_h) return;

        uint sx = gtid.x + 1u;
        uint sy = gtid.y + 1u;
        float cval = s_tile[sy][sx];
        float nv[8];
        nv[0] = s_tile[sy - 1u][sx - 1u];
        nv[1] = s_tile[sy - 1u][sx];
        nv[2] = s_tile[sy - 1u][sx + 1u];
        nv[3] = s_tile[sy][sx + 1u];
        nv[4] = s_tile[sy + 1u][sx + 1u];
        nv[5] = s_tile[sy + 1u][sx];
        nv[6] = s_tile[sy + 1u][sx - 1u];
        nv[7] = s_tile[sy][sx - 1u];

        float mn = cval;
        float mx = cval;
        float sum9 = cval;
        [unroll] for (int i = 0; i < 8; i++) {
            float v = nv[i];
            mn = min(mn, v);
            mx = max(mx, v);
            sum9 += v;
        }
        bool is_noise = false;
        // Adaptive local-mean + 1D axis local-extremum detection catches binary
        // 0/1 stochastic masks, 2x2 Bayer/blue-noise dither speckles, and dark
        // penumbra grain (under cars, inside interiors) while leaving clean
        // straight shadow edges and flat regions untouched.
        if ((mx - mn) > 0.06) {
            float thresh = sum9 * (1.0 / 9.0);
            // A circular 8-bit ring encodes all neighbours agreeing with
            // the centre. Opposite neighbours are four bits apart.
            uint ring = 0u;
            bool centre = cval > thresh;
            [unroll] for (int j = 0; j < 8; j++) {
                ring |= ((nv[j] > thresh) == centre) ? (1u << j) : 0u;
            }
            uint agree = countbits(ring);
            uint changes = countbits(ring ^ (((ring << 1u) & 255u) | (ring >> 7u)));
            // Dagger: a one-pixel line (the shadow of a wire, rope, fence rail
            // or pole) has exactly its two opposite neighbours on its side and
            // four side changes around it, like noise: it is detail, kept.
            bool thin_line = (agree == 2u) && ((ring & (ring >> 4u)) != 0u);
            // A lone speck stands out on both axes; a line only across one.
            bool speck = ((nv[7] - cval) * (nv[3] - cval) > 0.004)
                && ((nv[1] - cval) * (nv[5] - cval) > 0.004);
            is_noise = !thin_line && ((changes >= 4u) || (agree <= 1u) || speck);
            // A binary 2x2 island looks like four ordinary corners to a
            // 3x3 detector. Reject only corners with no continuation past
            // the island. Read the immutable input, never another group's output.
            bool island = false;
            [branch] if (ring == 0x0eu || ring == 0x38u || ring == 0xe0u || ring == 0x83u) {
                int dx = (ring == 0x0eu || ring == 0x38u) ? 1 : -1;
                int dy = (ring == 0x38u || ring == 0xe0u) ? 1 : -1;
                island = true;
                [unroll] for (int k = -1; k <= 2; k++) {
                    if ((m(p + int2(2 * dx, k * dy)) > thresh) == centre) island = false;
                    if (k < 2 && ((m(p + int2(k * dx, 2 * dy)) > thresh) == centre)) island = false;
                }
            }
            // Do not feed a bright impulse back into the Gaussian. Otherwise
            // even full blur spreads it to adjacent dark pixels before DLSS.
            // Require a coherent background and preserve opposing thin lines.
            [branch] if (agree <= 1u || island) {
                float bgMin = 1.0, bgMax = 0.0, bgSum = 0.0;
                [unroll] for (uint j = 0u; j < 8u; j++) {
                    if ((ring & (1u << j)) == 0u) {
                        bgMin = min(bgMin, nv[j]);
                        bgMax = max(bgMax, nv[j]);
                        bgSum += nv[j];
                    }
                }
                float bg = bgSum / float(8u - agree);
                if (bgMax - bgMin < 0.12 && abs(cval - bg) > 0.12) {
                    g_tmp[p] = bg + 4.0;
                    return;
                }
            }
            if (agree == 0u) {
                g_tmp[p] = cval + 4.0;
                return;
            }
        }
        // Pack the original mask value plus 2 where this pixel is noise.
        // Non-noisy pixels skip the Gaussian blur completely in pass 1.
        g_tmp[p] = cval + (is_noise ? 2.0 : 0.0);
    } else if (g_radius == 4) {
        // Phase 1A: Cooperatively load 10x10 neighborhood to detect whether any
        // pixel in this 8x8 tile has noise in its 3x3 neighborhood.
        if (flat == 0u) s_any_noise = 0u;
        [unroll] for (uint k = 0u; k < 2u; k++) {
            uint idx = flat + k * 64u;
            if (idx < 100u) {
                uint ly = idx / 10u;
                uint lx = idx - ly * 10u;
                s_tile[ly + 3u][lx + 3u] = t(origin + int2((int)lx - 1, (int)ly - 1));
            }
        }
        GroupMemoryBarrierWithGroupSync();

        uint cnt = 0u;
        float cv = 0.0;
        if (id.x < g_w && id.y < g_h) {
            int sx = (int)gtid.x + 4;
            int sy = (int)gtid.y + 4;
            cv = s_tile[sy][sx];
            [unroll] for (int ny = -1; ny <= 1; ny++) {
                [unroll] for (int nx = -1; nx <= 1; nx++) {
                    float sv = s_tile[sy + ny][sx + nx];
                    if (sv >= 2.0) {
                        cnt += (nx == 0 && ny == 0) ? (sv >= 4.0 ? 3u : 2u) : 1u;
                    }
                }
            }
            if (cnt > 0u) {
                InterlockedOr(s_any_noise, 1u);
            }
        }
        GroupMemoryBarrierWithGroupSync();

        // Phase 1B: reuse the inner 10x10 from phase 1A. Each lane owns its
        // four cells exclusively until the next sync. Only fetch the halo.
        // Sync remains in cbuffer-uniform flow control for FXC cs_5_1 safety.
        if (s_any_noise != 0u) {
            [unroll] for (uint k = 0u; k < 4u; k++) {
                uint idx = flat + k * 64u;
                uint lx = idx & 15u;
                uint ly = idx >> 4u;
                float v;
                [branch] if (lx >= 3u && lx < 13u && ly >= 3u && ly < 13u) {
                    v = s_tile[ly][lx];
                } else {
                    v = t(origin + int2((int)lx - 4, (int)ly - 4));
                }
                s_tile[ly][lx] = unpack_mask(v);
            }
        }
        GroupMemoryBarrierWithGroupSync();
        // Keep all 64 lanes active through the last sync, including border
        // lanes and clean centres. Each lane computes two horizontal sums.
        if (s_any_noise != 0u) {
            [unroll] for (uint half_row = 0u; half_row < 2u; half_row++) {
                uint y = gtid.y + half_row * 8u;
                float row = 0.0;
                [unroll] for (uint x = 0u; x < 9u; x++) {
                    row += W4[x] * s_tile[y][gtid.x + x];
                }
                s_rows[y][gtid.x] = row;
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (cnt == 0u) return; // Also covers pixels outside the render area.

        float orig = unpack_mask(cv);
        float sum = 0.0;
        [unroll] for (uint iy = 0u; iy < 9u; iy++) {
            sum += W4[iy] * s_rows[gtid.y + iy][gtid.x];
        }
        float blurred = sum * 0.04168281;
        // Smooth confidence feathering avoids hard 3x3 square block boundaries
        // where noisy penumbrae meet clean surfaces.
        float alpha = saturate(float(cnt) * 0.34);
        g_mask[p] = lerp(orig, blurred, alpha);
    } else {
        if (id.x >= g_w || id.y >= g_h) return;
        uint cnt = 0u;
        float cv = 0.0;
        [unroll] for (int ny = -1; ny <= 1; ny++) {
            [unroll] for (int nx = -1; nx <= 1; nx++) {
                float sv = t(p + int2(nx, ny));
                if (nx == 0 && ny == 0) cv = sv;
                if (sv >= 2.0) {
                    cnt += (nx == 0 && ny == 0) ? (sv >= 4.0 ? 3u : 2u) : 1u;
                }
            }
        }
        if (cnt == 0u) return;
        float orig = unpack_mask(cv);
        float sum = 0.0;
        float weights = 0.0;
        float k = 2.0 / max(float(g_radius * g_radius), 1.0);
        for (int y = -g_radius; y <= g_radius; y++) {
            float wy = exp(-k * float(y * y));
            float row = 0.0;
            float rwt = 0.0;
            for (int x = -g_radius; x <= g_radius; x++) {
                float wx = exp(-k * float(x * x));
                float v = t(p + int2(x, y));
                row += wx * unpack_mask(v);
                rwt += wx;
            }
            sum += wy * row;
            weights += wy * rwt;
        }
        float blurred = sum / weights;
        float alpha = saturate(float(cnt) * 0.34);
        g_mask[p] = lerp(orig, blurred, alpha);
    }
}
"#;

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    busy_pairs: AtomicU32,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    scratch: Mutex<Option<Scratch>>,
}

struct Scratch {
    texture: ID3D12Resource,
    owner: Weak<HostTexture>,
    last_frame: u64,
    stamp: u16,
}

// SAFETY: D3D12 resources and `Weak<HostTexture>` are safe to release on the reaper thread.
unsafe impl Send for Scratch {}

impl Scratch {
    // The shader independently checks this sequence at every pixel. Missed,
    // reordered or discarded recordings cannot supply stale visibility.
    fn acquire(&mut self, mask: &Arc<HostTexture>, temporal: bool) -> (ID3D12Resource, u32) {
        if !temporal {
            return (self.texture.clone(), 0);
        }
        let frame = crate::queue::presented();
        let forced_reset = RESET_PENDING.swap(false, Relaxed);
        let same_owner = self.owner.upgrade().is_some_and(|prev| Arc::ptr_eq(&prev, mask));
        let continuous = !forced_reset && self.last_frame.checked_add(1) == Some(frame) && same_owner;
        let previous = if continuous { self.stamp } else { 0 };
        self.owner = Arc::downgrade(mask);
        self.last_frame = frame;
        self.stamp = self.stamp.wrapping_add(1).max(1);
        (self.texture.clone(), (u32::from(previous) << 16) | u32::from(self.stamp))
    }
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device, compute: bool, adaptive: bool) -> Option<&'static Pass> {
    // Separate scratch and history for each queue. All UAV accesses to a
    // given texture are ordered by barriers on the same queue.
    static PASSES: [OnceLock<Option<Pass>>; 4] = [const { OnceLock::new() }; 4];
    PASSES[usize::from(compute) * 2 + usize::from(adaptive)].get_or_init(|| {
        Pass::new(device, adaptive).map_err(|e| {
            tracing::warn!(%e, adaptive, "shadow filter pipeline unavailable");
        }).ok()
    }).as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device, adaptive: bool) -> windows::core::Result<Pass> {
        use windows::core::s;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 2,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        }];
        let params = [
            crate::host::root_param_constants(0, 4),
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
        let baked = include_bytes!(concat!(env!("OUT_DIR"), "/shadow_resolve.cso"));
        let code = if adaptive && !baked.is_empty() {
            baked.to_vec()
        } else {
            let source = if adaptive { include_str!("shadow_resolve.hlsl") } else { SOURCE };
            crate::host::compile(source, s!("main"), s!("cs_5_1"))?
        };
        // SAFETY: the descriptions point at live data; plain creations.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let pipeline: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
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
                pipeline,
                scratch: Mutex::new(None),
            })
        }
    }

    /// Temporal mode reserves a second, non-overlapping region below the snapshot.
    fn scratch(&self, device: &ID3D12Device, width: u64, height: u32, format: DXGI_FORMAT,
               mask: &Arc<HostTexture>, temporal: bool) -> Option<(ID3D12Resource, u32)> {
        let height = if temporal { height.checked_mul(2)? } else { height };
        if height > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION {
            return None;
        }
        let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = scratch.as_mut() {
            // SAFETY: a live resource.
            let d = unsafe { s.texture.GetDesc() };
            if (d.Width, d.Height, d.Format) == (width, height, format) {
                return Some(s.acquire(mask, temporal));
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
        // SAFETY: plain creation of a texture that stays in UAV state.
        let result = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut made)
        };
        match (result, made) {
            (Ok(()), Some(t)) => {
                crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &t);
                if let Some(old) = scratch.replace(Scratch {
                    texture: t, owner: Weak::new(), last_frame: 0, stamp: 0,
                }) {
                    crate::host::drop_later(old);
                }
                let s = scratch.as_mut()?;
                Some(s.acquire(mask, temporal))
            }
            (result, _) => {
                tracing::warn!(width, height, ?result, "shadow filter scratch allocation failed");
                None
            }
        }
    }
}

fn typed_load(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

/// The two passes on `mask`, which is in UNORDERED_ACCESS on `list`.
fn record(list: &HostList, owner: &Arc<HostTexture>, title_sync_before: u32) {
    let mask = &owner.texture;
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    static SCRATCH_FORMAT: OnceLock<Option<DXGI_FORMAT>> = OnceLock::new();
    let Some(scratch_fmt) = *SCRATCH_FORMAT.get_or_init(|| {
        if !typed_load(device, DXGI_FORMAT_R8_UNORM) {
            give_up("typed UAV loads of R8_UNORM not supported here".to_owned());
            return None;
        }
        if typed_load(device, DXGI_FORMAT_R16_FLOAT) {
            Some(DXGI_FORMAT_R16_FLOAT)
        } else if typed_load(device, DXGI_FORMAT_R32_FLOAT) {
            Some(DXGI_FORMAT_R32_FLOAT)
        } else {
            give_up("typed UAV loads of R16_FLOAT or R32_FLOAT not supported here".to_owned());
            None
        }
    }) else {
        return;
    };
    // SAFETY: a live resource.
    let desc = unsafe { mask.GetDesc() };
    if desc.Format != DXGI_FORMAT_R8_UNORM || desc.Width == 0 || desc.Height == 0 {
        return;
    }
    let (w, h) = (desc.Width as u32, desc.Height);
    let prepare = |selected: Mode| {
        let adaptive = selected != Mode::Classic;
        let format = if adaptive { DXGI_FORMAT_R32_UINT } else { scratch_fmt };
        static UINT_OK: OnceLock<bool> = OnceLock::new();
        if adaptive && !*UINT_OK.get_or_init(|| typed_load(device, DXGI_FORMAT_R32_UINT)) {
            return None;
        }
        let pass = pass(device, list.compute, adaptive)?;
        let (scratch, stamps) = pass.scratch(device, desc.Width, desc.Height, format, owner, selected == Mode::Temporal)?;
        Some((pass, scratch, format, if adaptive { stamps } else { radius() }, selected))
    };
    let requested = if FALLBACK.load(Relaxed) { Mode::Classic } else { mode() };
    let ready = prepare(requested).or_else(|| {
        if requested == Mode::Classic { return None; }
        if !FALLBACK.swap(true, Relaxed) {
            tracing::warn!("adaptive shadow filter unavailable, using classic");
        }
        prepare(Mode::Classic)
    });
    let Some((pass, scratch, scratch_fmt, param, selected)) = ready else {
        give_up("no compatible shadow pipeline or scratch".into());
        return;
    };
    let Some(slot) = list.claim_view_pair(&pass.busy_pairs) else { return };
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
    let uav = |format| D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    // Resource-scoped UAV barriers avoid stalling unrelated GPU work on the pipe.
    let before_mask = crate::barriers::uav_texture(
        mask,
        crate::barriers::SYNC_ALL_SHADING,
        crate::barriers::SYNC_COMPUTE_SHADING,
    );
    let scratch_order = crate::barriers::uav_texture(
        &scratch,
        crate::barriers::SYNC_COMPUTE_SHADING,
        crate::barriers::SYNC_COMPUTE_SHADING,
    );
    // The previous invocation read this same scratch UAV in pass 1.
    // Order those reads before pass 0 overwrites it, in the existing batch.
    let before_pass = [before_mask, scratch_order];
    // Pass 0 reads the mask and writes scratch. Pass 1 reverses both
    // accesses, including cross-group neighbourhood reads at tile borders.
    let between_passes = [scratch_order, crate::barriers::uav_texture(
        mask,
        crate::barriers::SYNC_COMPUTE_SHADING,
        crate::barriers::SYNC_COMPUTE_SHADING,
    )];
    // The title's immediately following barrier transitions `mask` out of UAV to
    // SHADER_RESOURCE; only emit a post-pass-1 barrier if its sync_before does
    // not already cover compute shading.
    let covered_by_title = title_sync_before
        & (crate::barriers::SYNC_ALL | crate::barriers::SYNC_ALL_SHADING | crate::barriers::SYNC_COMPUTE_SHADING)
        != 0;
    list.note_gpu_work();
    crate::cardzones::own(list, "layer: shadow mask smoothing");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("shadow mask smoothing (ours) {w}x{h}"));
    let l = &list.list;
    // Match the actual pipeline, including the classic fallback.
    let group = if selected == Mode::Classic { CLASSIC_GROUP } else { RESOLVE_GROUP };
    let groups = (w.div_ceil(group), h.div_ceil(group));
    // SAFETY: an open list; slots of our heap; the mask is in
    // UNORDERED_ACCESS (the title's next barrier takes it out of it) and kept
    // alive by the barrier call's copies; our scratch stays in UAV state.
    unsafe {
        device.CreateUnorderedAccessView(mask, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R8_UNORM)), cpu(0));
        device.CreateUnorderedAccessView(&scratch, None::<&ID3D12Resource>, Some(&uav(scratch_fmt)), cpu(1));
        crate::barriers::record_textures7(&list.list7, &before_pass);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(&pass.pipeline);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) });
        let params0 = [w, h, 0u32, param];
        l.SetComputeRoot32BitConstants(0, 4, params0.as_ptr().cast(), 0);
        l.Dispatch(groups.0, groups.1, 1);
        crate::barriers::record_textures7(&list.list7, &between_passes);
        let params1 = [w, h, 1u32, param];
        l.SetComputeRoot32BitConstants(0, 4, params1.as_ptr().cast(), 0);
        l.Dispatch(groups.0, groups.1, 1);
        if !covered_by_title {
            let after_mask = [crate::barriers::uav_texture(
                mask,
                crate::barriers::SYNC_COMPUTE_SHADING,
                crate::barriers::SYNC_ALL_SHADING,
            )];
            crate::barriers::record_textures7(&list.list7, &after_mask);
        }
    }
    list.keep(&scratch);
    list.keep(mask);
    RAN.with(|r| r.set(true));
    let runs = RUNS.fetch_add(1, Relaxed).wrapping_add(1);
    if selected == Mode::Temporal && param >> 16 != 0 {
        HISTORY_PAIRS.fetch_add(1, Relaxed);
    }
    if runs == 1 || (crate::capture::full_report() && runs % 300 == 0) {
        tracing::info!(?selected, width = w, height = h, scratch_format = scratch_fmt.0, runs,
            history_eligible = HISTORY_PAIRS.load(Relaxed), "shadow mask smoothing: recorded");
    }
}

#[cfg(test)]
mod tests {
    use super::SOURCE;

    #[test]
    fn shadowfix_shader_compiles_cleanly() {
        use windows::core::s;
        let bytecode = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("shadowfix shader failed to compile: {e}"));
        assert!(bytecode.len() > 64);
    }

    #[test]
    fn shadow_resolve_shader_compiles_cleanly() {
        use windows::core::s;
        let bytecode = crate::host::compile(include_str!("shadow_resolve.hlsl"), s!("main"), s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("shadow_resolve shader failed to compile: {e}"));
        assert!(bytecode.len() > 64);
    }
}
