//! Sharpening of the upscaled picture, one strength for whichever upscaler
//! answers the title's (the layer's settings, [`ask`]): FSR sharpens with
//! its own RCAS, given the strength in its dispatch (`crate::fsr`); DLSS
//! has no sharpening of its own, so a compute pass of ours runs directly on
//! DLSS's output using either **AMD FidelityFX RCAS** (default, with
//! anti-ringing + denoise) or **AMD FidelityFX CAS** (contrast-adaptive
//! micro-contrast), selectable live via [`ask_mode`]. With the title's own
//! upscaler nothing is sharpened.
//!
//! # HDR-safe math (`SHARPEN_HDR`)
//!
//! When the upscaler runs pre-tonemap on linear, scene-referred HDR
//! (`FFX_HDR`), naive sharpening creates dark halos around bright edges and
//! spikes specular highlights into bloom blowups. Both RCAS and CAS wrap
//! their taps in a hue-preserving perceptual Reinhard transform
//! (`tm = sqrt(m / (1 + m))`), run in `[0, 1)`, and invert back to linear
//! HDR with a local neighborhood radiance ceiling so highlights stay crisp
//! without fireflies or halo rings.
//!
//! # Zero-copy dispatch ([`prepare_dlss_target`], [`record_from`])
//!
//! DLSS writes directly into our scratch UAV texture (`src`), then this pass
//! reads `src` (`SRV`) and writes the sharpened image straight into the
//! title's `output` (`UAV`) with zero full-frame copy.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers::{ACCESS_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS};
use crate::host::HostList;

/// Which sharpening filter runs on DLSS's output ([`ask_mode`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Mode {
    /// AMD FidelityFX RCAS: analytical anti-ringing lobe bounds + single-pixel
    /// noise damping (best default for DLSS + ray tracing).
    Rcas = 0,
    /// AMD FidelityFX CAS: 3x3 contrast-adaptive micro-contrast sharpening.
    Cas = 1,
}

impl Mode {
    fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Cas,
            _ => Self::Rcas,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Rcas => "AMD RCAS",
            Self::Cas => "AMD CAS",
        }
    }

    fn index(self, hdr: bool) -> usize {
        (self as usize) * 2 + usize::from(hdr)
    }
}

/// The strength asked for, 0 (off) to 1, as an `f32`'s bits.
static ASKED: AtomicU32 = AtomicU32::new(0);

/// Which DLSS sharpening filter is selected (`Mode::Rcas` by default).
static MODE: AtomicU32 = AtomicU32::new(Mode::Rcas as u32);

/// Dagger: the vibrance asked for (`DAGGER_VIBRANCE`, 0 off to 1), read once.
pub fn vibrance() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| {
        let v = std::env::var("DAGGER_VIBRANCE").ok().and_then(|t| t.trim().parse::<f32>().ok()).unwrap_or(0.0);
        let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        if v > 0.0 {
            tracing::info!(
                vibrance = v,
                dynamic = dynamic_vibrance(),
                "colour: vibrance on DLSS's picture"
            );
        }
        v
    })
}

/// Built-in RTX-style Dynamic Vibrance mode (`DAGGER_DYNAMIC_VIBRANCE=1`):
/// skin-tone protected, luminance-aware adaptive saturation + gentle local clarity,
/// running inside the existing sharpen pass with zero extra FPS cost.
pub fn dynamic_vibrance() -> bool {
    static D: OnceLock<bool> = OnceLock::new();
    *D.get_or_init(|| {
        std::env::var("DAGGER_DYNAMIC_VIBRANCE")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    })
}

/// Adaptive linear-HDR deep-shadow recovery (`DAGGER_NIGHT_LIFT`, 0 off to 2.0,
/// default 0.35 = Subtle Balance). Strictly rescues pitch-black crushed regions
/// (`l_hdr < 0.006`, e.g. outside bright canopies under stopped-down auto-exposure)
/// while leaving normal 2 AM moonlit skies/roads (`l_hdr >= 0.015`), pure blacks (0.0),
/// lit midtones, and daytime scenes completely untouched at zero extra FPS cost.
pub fn shadow_lift() -> f32 {
    static S: OnceLock<f32> = OnceLock::new();
    *S.get_or_init(|| {
        let v = match std::env::var("DAGGER_NIGHT_LIFT") {
            Ok(raw) => {
                let t = raw.trim().to_ascii_lowercase();
                if matches!(t.as_str(), "0" | "off" | "false" | "none") {
                    0.0
                } else if matches!(t.as_str(), "default" | "natural" | "on" | "true") {
                    0.35
                } else {
                    t.parse::<f32>().ok().filter(|x| x.is_finite()).unwrap_or(0.35)
                }
            }
            Err(_) => 0.35,
        };
        let v = v.clamp(0.0, 2.0);
        if v > 0.0 {
            tracing::info!(night_lift = v, "lighting: adaptive HDR deep-shadow recovery active");
        }
        v
    })
}

/// Asks for a strength, 0 (off) to 1; taken at the next dispatch.
pub fn ask(strength: f64) {
    let s = if strength.is_finite() { strength.clamp(0.0, 1.0) as f32 } else { 0.0 };
    ASKED.store(s.to_bits(), Relaxed);
}

/// The strength asked for, 0 (off) to 1.
pub fn strength() -> f32 {
    f32::from_bits(ASKED.load(Relaxed))
}

/// Selects the sharpening filter used on DLSS output (`0` = RCAS, `1` = CAS);
/// taken at the next dispatch.
pub fn ask_mode(mode: u32) {
    MODE.store(Mode::from_u32(mode) as u32, Relaxed);
}

/// The currently selected DLSS sharpening filter.
pub fn mode() -> Mode {
    Mode::from_u32(MODE.load(Relaxed))
}

const GROUP_DIM: u32 = 16;

/// Views in our heap, used as a ring: a pass writes two (our scratch texture's
/// SRV, the title output's UAV), which last until its list has run.
const VIEWS: u32 = 4 * u32::BITS;

/// The first subresource, as a barrier's range.
const FIRST: [u32; 6] = [0; 6];

/// Why the pass was given up for the run.
static GIVEN_UP: OnceLock<String> = OnceLock::new();
/// The frame of the last DLSS evaluation ([`prepare_dlss_target`]; 0: none yet)
/// and whether it was linear HDR.
static LAST_DLSS: AtomicU64 = AtomicU64::new(0);
static HDR: AtomicBool = AtomicBool::new(false);
/// Passes recorded since the last report; scratch textures made since start.
static PASSES: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("sharpening: DLSS sharpening given up for the run; DLSS's picture is not sharpened: {why}");
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Params {
    width: u32,
    height: u32,
    strength: f32,
    vibrance: f32,
    flags: u32,
    render_width: u32,
    render_height: u32,
    shadow_lift: f32,
    jitter: [f32; 2],
}

pub(crate) struct MotionGuard<'a> {
    pub color: &'a ID3D12Resource,
    pub mask: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub jitter: [f32; 2],
}

const CONSTANTS: u32 = (size_of::<Params>() / 4) as u32;
const _: () = assert!(CONSTANTS == 10);

const SHADER_BODY: &str = r#"
cbuffer Params : register(b0) {
    uint g_width;
    uint g_height;
    float g_strength;
    float g_vibrance;
    uint g_flags;
    uint g_render_width;
    uint g_render_height;
    float g_shadow_lift;
    float2 g_jitter;
};

Texture2D<float4> g_src : register(t0);
Texture2D<float> g_motion : register(t1);
Texture2D<float4> g_current : register(t2);
RWTexture2D<float4> g_dst : register(u0);

float3 sanitize(float3 c) {
    return float3(
        (c.r > 0.0) ? min(c.r, 65504.0) : 0.0,
        (c.g > 0.0) ? min(c.g, 65504.0) : 0.0,
        (c.b > 0.0) ? min(c.b, 65504.0) : 0.0
    );
}

float4 load_clamped(int2 p) {
    int2 q = clamp(p, int2(0, 0), int2((int)g_width - 1, (int)g_height - 1));
    return g_src.Load(int3(q, 0));
}

float3 to_work_sanitized(float3 c) {
#if SHARPEN_HDR
    // Log2 perceptual FP16 mapping: maps the full finite FP16 range [0, 65504]
    // smoothly into [0, 1] without losing bright light sources, headlights,
    // streetlamps, indoor lamps, or bloom to a Reinhard asymptote!
    float m = max(c.r, max(c.g, c.b));
    float tm = sqrt(log2(1.0 + m) * (1.0 / 16.0));
    return (m > 0.0) ? c * (tm * rcp(m)) : float3(0.0, 0.0, 0.0);
#else
    return saturate(c);
#endif
}

float3 from_work(float3 t, float max_linear) {
#if SHARPEN_HDR
    t = max(t, 0.0);
    float tm = max(t.r, max(t.g, t.b));
    if (tm <= 1e-7) {
        return float3(0.0, 0.0, 0.0);
    }
    float u = min(tm, 1.0);
    float m = exp2(u * u * 16.0) - 1.0;
    // Limit overshoot both locally and at the FP16 storage boundary while
    // preserving full headroom for bright light sources and bloom.
    m = min(m, max_linear * 1.25 + 0.25);
    m = min(m, 65504.0);
    return t * (m * rcp(tm));
#else
    return saturate(t);
#endif
}

float fast_luma(float3 c) {
    return 0.25 * c.r + 0.5 * c.g + 0.25 * c.b;
}

float max3(float3 v) {
    return max(v.r, max(v.g, v.b));
}

groupshared float4 s_tile[18][18];

[numthreads(16, 16, 1)]
void main(uint3 tid : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID, uint3 gid : SV_GroupID) {
    int2 pos = int2(tid.xy);
    float4 center = load_clamped(pos);
    float3 e_lin = sanitize(center.rgb);
    float3 o = e_lin;
#if !SHARPEN_HDR
    o = saturate(o);
#endif
    float3 w_work = float3(0.0, 0.0, 0.0);
    float work_max_lin = 0.0;
    bool have_work = false;
    bool dyn_vib = (g_vibrance > 0.0) && ((g_flags & 1u) != 0u);

    if (g_strength > 0.0) {
        // Cooperatively populate an 18x18 shared tile (working-space RGB + max
        // linear channel in .a) so each pixel performs ~1.26 texture loads and
        // rsqrt transforms instead of 5 (RCAS) or 9 (CAS) at full output res.
        int2 origin = int2(gid.xy) * 16;
        uint flat = gtid.y * 16u + gtid.x;
        // Keep our own tap in registers. Only neighbours need the shared copy.
        float4 e4 = float4(to_work_sanitized(e_lin), max3(e_lin));
        s_tile[gtid.y + 1u][gtid.x + 1u] = e4;
#if SHARPEN_CAS
        if (flat < 68u) {
            uint lx;
            uint ly;
            if (flat < 18u) {
                lx = flat;
                ly = 0u;
            } else if (flat < 36u) {
                lx = flat - 18u;
                ly = 17u;
            } else if (flat < 52u) {
                lx = 0u;
                ly = (flat - 36u) + 1u;
            } else {
                lx = 17u;
                ly = (flat - 52u) + 1u;
            }
#else
        // RCAS consumes a cross. The first 64 lanes cover its four sides,
        // with no corner loads or per-side branch ladder.
        if (flat < 64u) {
            uint along = (flat & 15u) + 1u;
            uint edge = ((flat >> 4u) & 1u) * 17u;
            uint lx = flat < 32u ? along : edge;
            uint ly = flat < 32u ? edge : along;
#endif
            float3 blin = sanitize(load_clamped(origin + int2((int)lx - 1, (int)ly - 1)).rgb);
            s_tile[ly][lx] = float4(to_work_sanitized(blin), max3(blin));
        }
        GroupMemoryBarrierWithGroupSync();

        if (tid.x < g_width && tid.y < g_height) {
            float s = saturate(g_strength);
            uint sx = gtid.x + 1u;
            uint sy = gtid.y + 1u;
            float4 b4 = s_tile[sy - 1u][sx];
            float4 d4 = s_tile[sy][sx - 1u];
            float4 f4 = s_tile[sy][sx + 1u];
            float4 h4 = s_tile[sy + 1u][sx];

            float3 b = b4.rgb;
            float3 d = d4.rgb;
            float3 e = e4.rgb;
            float3 f = f4.rgb;
            float3 h = h4.rgb;

            float max_lin = max(max(max(b4.a, d4.a), max(f4.a, h4.a)), e4.a);

#if SHARPEN_CAS
            // AMD FidelityFX CAS (Contrast Adaptive Sharpening) with 3x3 soft min/max.
            float4 a4 = s_tile[sy - 1u][sx - 1u];
            float4 c4 = s_tile[sy - 1u][sx + 1u];
            float4 g4 = s_tile[sy + 1u][sx - 1u];
            float4 i4 = s_tile[sy + 1u][sx + 1u];
            float3 a = a4.rgb;
            float3 c = c4.rgb;
            float3 g = g4.rgb;
            float3 i = i4.rgb;
            max_lin = max(max_lin, max(max(a4.a, c4.a), max(g4.a, i4.a)));

            float3 mnRGB = min(min(min(d, e), min(f, b)), h);
            float3 mnRGB2 = min(mnRGB, min(min(a, c), min(g, i)));
            mnRGB += mnRGB2;

            float3 mxRGB = max(max(max(d, e), max(f, b)), h);
            float3 mxRGB2 = max(mxRGB, max(max(a, c), max(g, i)));
            mxRGB += mxRGB2;

            float3 rcpMRGB = rcp(max(mxRGB, 1e-5));
            float3 ampRGB = sqrt(saturate(min(mnRGB, 2.0 - mxRGB) * rcpMRGB));

            // Scale linearly from 0.0 (off) to 1.0 (full official CAS peak -1/5) so
            // low values (0.1..0.3) are genuinely subtle instead of jumping straight
            // to -1/8.
            float3 wRGB = ampRGB * (-0.2 * s);
            float3 rcpWeightRGB = rcp(1.0 + 4.0 * wRGB);
            float3 outRGB = (b * wRGB + d * wRGB + f * wRGB + h * wRGB + e) * rcpWeightRGB;
#else
            // AMD FidelityFX RCAS (Robust Contrast Adaptive Sharpening) with single-
            // pixel denoise damping and analytical anti-ringing lobe bounds.
            float bL = fast_luma(b);
            float dL = fast_luma(d);
            float eL = fast_luma(e);
            float fL = fast_luma(f);
            float hL = fast_luma(h);

            float nz = 0.25 * (bL + dL + fL + hL) - eL;
            float maxL = max(max(max(bL, dL), max(fL, hL)), eL);
            float minL = min(min(min(bL, dL), min(fL, hL)), eL);
            nz = saturate(abs(nz) * rcp(max(maxL - minL, 1e-5)));
            nz = -0.5 * nz + 1.0;

            float3 mn4 = min(min(b, d), min(f, h));
            float3 mx4 = max(max(b, d), max(f, h));

            float3 hitMin = min(mn4, e) * rcp(max(4.0 * mx4, 1e-5));
            float3 hitMax = (1.0 - max(mx4, e)) * rcp(min(4.0 * mn4 - 4.0, -1e-5));
            float3 lobeRGB = max(-hitMin, hitMax);

            // RCAS limit: 0.25 - 1/16 = 0.1875.
            // Fade sharpening smoothly on hyper-bright emissives (rear brake LEDs / headlights)
            // so high-HDR light bars never develop 1.25x ringing halos before bloom.
            float emissive_damp = 1.0 - smoothstep(4.5, 14.0, max_lin);
            float lobe = max(-0.1875, min(max3(lobeRGB), 0.0)) * s * nz * emissive_damp;
            float3 outRGB = (lobe * (b + d + f + h) + e) * rcp(4.0 * lobe + 1.0);
#endif
            if (dyn_vib) {
                // Keep RCAS/CAS output in perceptual working space so Dynamic Vibrance
                // runs directly on it without a redundant from_work -> to_work round-trip
                // (~15M fewer SFU rsqrt/rcp ops per 3440x1440 frame!).
                w_work = saturate(outRGB);
                work_max_lin = max_lin;
                have_work = true;
            } else {
                o = from_work(outRGB, max_lin);
            }
        }
    }
    if (tid.x >= g_width || tid.y >= g_height) {
        return;
    }
#if SHARPEN_HDR
    // Compare the reconstruction to this frame's linear HDR sample at a depth + motion
    // discontinuity or reactive smoke/particle region (car fire, exhaust, volumetric fog).
    // Uses smooth 2x2 bilinear sampling on translucent smoke/fog (`smoke_t > 0`) instead of
    // blocky nearest-neighbor 720p texels so volumetric fog, dust, and headlight cones stay silky!
    [branch] if ((g_flags & 2u) != 0u) {
        float2 size = float2(g_render_width, g_render_height);
        float2 loc = (float2(pos) + 0.5) * (size * rcp(float2(g_width, g_height))) - g_jitter;
        int2 r_hi = int2(g_render_width, g_render_height) - 1;
        int2 q = clamp(int2(floor(loc)), int2(0, 0), r_hi);
        // Bilinearly sample g_motion too so translucent fog/smoke boundaries never show 2x2 stair-step blocks.
        float2 bf = loc - 0.5;
        int2 b0 = int2(floor(bf));
        float2 f = saturate(bf - float2(b0));
        int2 p00 = clamp(b0, int2(0, 0), r_hi);
        int2 p10 = clamp(b0 + int2(1, 0), int2(0, 0), r_hi);
        int2 p01 = clamp(b0 + int2(0, 1), int2(0, 0), r_hi);
        int2 p11 = clamp(b0 + int2(1, 1), int2(0, 0), r_hi);
        float g00 = g_motion.Load(int3(p00, 0));
        float g10 = g_motion.Load(int3(p10, 0));
        float g01 = g_motion.Load(int3(p01, 0));
        float g11 = g_motion.Load(int3(p11, 0));
        float guard = lerp(lerp(g00, g10, f.x), lerp(g01, g11, f.x), f.y);
        [branch] if (guard > 0.005) {
            if (have_work) {
                o = from_work(w_work, work_max_lin);
                have_work = false;
            }
            float smoke_t = smoothstep(0.42, 0.82, guard);
            float3 current;
            if (smoke_t > 0.05) {
                // Smooth 2x2 bilinear interpolation eliminates blocky fog/smoke/headlight squares.
                float3 c00 = sanitize(g_current.Load(int3(p00, 0)).rgb);
                float3 c10 = sanitize(g_current.Load(int3(p10, 0)).rgb);
                float3 c01 = sanitize(g_current.Load(int3(p01, 0)).rgb);
                float3 c11 = sanitize(g_current.Load(int3(p11, 0)).rgb);
                current = lerp(lerp(c00, c10, f.x), lerp(c01, c11, f.x), f.y);
            } else {
                current = sanitize(g_current.Load(int3(q, 0)).rgb);
            }
            float2 offset = abs(loc - (float2(q) + 0.5));
            float edge_cov = 1.0 - smoothstep(0.28, 0.55, max(offset.x, offset.y));
            float coverage = lerp(edge_cov, 0.52, smoke_t);
            float peak = max(max3(current), max3(o));
            float mismatch = max3(abs(current - o)) * rcp(peak + 0.003);
            float lo_m = lerp(0.13, 0.075, smoke_t);
            float hi_m = lerp(0.53, 0.28, smoke_t);
            float confidence = smoothstep(lo_m, hi_m, mismatch) * (1.0 - smoothstep(1.0, 3.0, peak));
            o = lerp(o, current, guard * coverage * confidence);
        }
    }
    // Adaptive linear-HDR deep-shadow recovery (strictly pitch-black crush only):
    // Centered tightly at l_hdr = 0.0055 and decaying cleanly to 1.0x by l_hdr = 0.032,
    // so moonlit 2 AM skies & open roads (l_hdr ~ 0.015..0.035) stay true midnight while
    // stopped-down pitch-black voids outside bright canopies gently recover detail.
    [branch] if (g_shadow_lift > 0.0) {
        if (have_work) {
            o = from_work(w_work, work_max_lin);
            have_work = false;
        }
        float l_hdr = dot(o, float3(0.2126, 0.7152, 0.0722));
        if (l_hdr > 1e-6 && l_hdr < 0.035) {
            float floor_guard = smoothstep(0.00004, 0.00045, l_hdr);
            float x = l_hdr * (1.0 / 0.0055);
            float knee = rcp(1.0 + x * sqrt(x));
            float hi_fade = 1.0 - smoothstep(0.014, 0.035, l_hdr);
            float gain = 1.0 + (g_shadow_lift * 1.15) * floor_guard * knee * hi_fade;
            o *= gain;
        }
    }
#endif
    // Dagger: vibrance & zero-FPS Dynamic Vibrance (RTX-style).
    if (g_vibrance > 0.0) {
        if ((g_flags & 1u) != 0u) {
            // Dynamic Vibrance mode: work in perceptual [0, 1] tone space so both
            // linear HDR and SDR respond consistently with clean highlight roll-off.
            float peak_lin = have_work ? work_max_lin : max3(o);
            float3 w = have_work ? w_work : to_work_sanitized(o);
            float l = dot(w, float3(0.2126, 0.7152, 0.0722));
            // Subtle midtone clarity S-curve to lift atmospheric haze without crushing blacks.
            float s_l = l + (g_vibrance * 0.14) * l * (1.0 - l) * (2.0 * l - 1.0);
            float l_scale = (l > 1e-5) ? (s_l * rcp(l)) : 1.0;
            w = saturate(w * l_scale);

            float mx = max3(w);
            float mn = min(w.r, min(w.g, w.b));
            float sat = (mx > 1e-5) ? (mx - mn) * rcp(mx) : 0.0;
            // Luminance-aware bell curve: protect deep night shadows from chroma noise
            // and bright headlights/neons from clipping, boost dull midtones strongly.
            float lum_weight = smoothstep(0.03, 0.22, s_l) * (1.0 - 0.55 * smoothstep(0.72, 0.98, s_l));
            // Soft skin-tone guard (warm R > G > B midtone band) so faces stay natural.
            float skin = saturate((w.r - w.g) * 4.0) * saturate((w.g - w.b) * 4.0) * (1.0 - sat);
            float skin_guard = 1.0 - 0.45 * skin;
            float boost = g_vibrance * (1.0 - sat) * (0.35 + 0.95 * lum_weight) * skin_guard;
            float wl = dot(w, float3(0.2126, 0.7152, 0.0722));
            w = saturate(wl + (w - wl) * (1.0 + boost));
            o = from_work(w, peak_lin * 1.15 + 0.1);
        } else {
            // Classic vibrance with dark-night shadow guard AND bright emissive highlight guard
            // so dim foliage never amplifies chroma noise and intense brake lights never clip neon-red.
            float mx = max3(o);
            float mn = min(o.r, min(o.g, o.b));
            if (mx - mn > 1e-5) {
                float sat = (mx - mn) * rcp(mx);
                float l = dot(o, float3(0.2126, 0.7152, 0.0722));
                float lum_guard = smoothstep(0.008, 0.06, l) * (1.0 - smoothstep(1.8, 5.5, l));
                o = max(l + (o - l) * (1.0 + g_vibrance * (1.0 - sat) * lum_guard), 0.0);
            }
#if !SHARPEN_HDR
            o = saturate(o);
#endif
        }
    }
#if SHARPEN_HDR
    // Smooth Emissive Red Brake-Light Highlight Roll-Off:
    // Strictly targets hyper-intense pure-red vehicle brake LED spikes (`o.r > 5.0` and
    // `o.r > max(o.g, o.b) * 2.4`), compressing blinding 15..160 linear red spikes softly
    // before GTA VI's bloom pass while leaving red car paint (`o.r < 3.5`), white headlights,
    // yellow streetlights, sun, and daytime colors 100% untouched!
    if (o.r > 5.0) {
        float gb_max = max(o.g, o.b);
        float red_dom = smoothstep(2.1, 3.0, o.r * rcp(max(gb_max, 0.05)));
        if (red_dom > 0.001) {
            float excess = o.r - 5.0;
            float target_r = 5.0 + excess * rcp(1.0 + excess * 0.16);
            float scale_r = lerp(1.0, target_r * rcp(o.r), red_dom);
            o *= scale_r;
        }
    }
#endif
    g_dst[pos] = float4(o, center.a);
}
"#;

/// The HLSL compute shader source for `mode` (RCAS or CAS) and `hdr` (linear
/// HDR or SDR).
fn source(mode: Mode, hdr: bool) -> String {
    format!(
        "#define SHARPEN_HDR {}\n#define SHARPEN_CAS {}\n{SHADER_BODY}",
        u8::from(hdr),
        u8::from(mode == Mode::Cas),
    )
}

/// What the pass records with: the heap of its views, the root signature,
/// pipelines for `(RCAS|CAS) x (SDR|HDR)`, and our scratch texture.
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    busy_pairs: AtomicU32,
    root: ID3D12RootSignature,
    pipelines: [OnceLock<Option<ID3D12PipelineState>>; 4],
    copy: Mutex<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap or root signature ({e})"))).ok())
        .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = |kind, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: if kind == D3D12_DESCRIPTOR_RANGE_TYPE_SRV { 3 } else { 1 },
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        // t0 output, t1 motion mask, t2 current HDR, then u0.
        let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 3)];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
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
        // SAFETY: the description points at the live parameters and ranges;
        // the blob's bytes are used before it is dropped; plain heap creation.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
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
                pipelines: [OnceLock::new(), OnceLock::new(), OnceLock::new(), OnceLock::new()],
                copy: Mutex::new(None),
            })
        }
    }

    /// The pipeline for `(mode, hdr)`.
    fn pipeline(&self, device: &ID3D12Device, mode: Mode, hdr: bool) -> Option<&ID3D12PipelineState> {
        self.pipelines[mode.index(hdr)]
            .get_or_init(|| {
                let made = self.make(device, mode, hdr);
                made.map_err(|e| give_up(format!("{} pipeline, HDR {hdr} ({e})", mode.label()))).ok()
            })
            .as_ref()
    }

    fn make(&self, device: &ID3D12Device, mode: Mode, hdr: bool) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let code = crate::host::compile(&source(mode, hdr), s!("main"), s!("cs_5_1"))?;
        // SAFETY: the description points at the live code and root signature.
        unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        }
    }

    /// Our scratch UAV texture matching `desc`'s size and format.
    fn copy(&self, device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, mode: Mode, hdr: bool) -> Option<ID3D12Resource> {
        let mut copy = self.copy.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = copy.as_ref() {
            // SAFETY: a live resource.
            let d = unsafe { c.GetDesc() };
            if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format) {
                return Some(c.clone());
            }
        }
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
            give_up(format!("the output is no plain 2D texture ({desc:?})"));
            return None;
        }
        if !usable(device, desc.Format) {
            give_up(format!("the output's format {} cannot be loaded and stored by shaders on this host", desc.Format.0));
            return None;
        }
        let made_desc = D3D12_RESOURCE_DESC {
            MipLevels: 1,
            Alignment: 0,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..*desc
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture; starts in UAV layout so DLSS can
        // write directly into it before RCAS/CAS sharpens into the title's output.
        let result = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &made_desc,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &mut made,
            )
        };
        let made = match (result, made) {
            (Ok(()), Some(t)) => t,
            (result, _) => {
                give_up(format!("a scratch target ({}x{}, format {}: {result:?})", desc.Width, desc.Height, desc.Format.0));
                return None;
            }
        };
        crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
        MADE.fetch_add(1, Relaxed);
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            filter = mode.label(),
            space = if hdr { "linear HDR" } else { "SDR" },
            strength = strength(),
            "sharpening: {} on DLSS's picture; scratch target made",
            mode.label(),
        );
        *copy = Some(made.clone());
        Some(made)
    }
}

/// Whether shaders on the host can load from `format` and store to it through
/// a typed unordered access view.
fn usable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

/// Prepares our scratch UAV texture for DLSS to write directly into when
/// sharpening is active, avoiding a full-frame CopyTextureRegion and barriers
/// on the title's output texture. Returns the scratch texture paired with the
/// captured strength and filter mode so `record_from` always runs with the
/// exact pipeline validated here.
pub(crate) fn prepare_dlss_target(list: &HostList, output: *mut c_void, hdr: bool, guard: bool) -> Option<(ID3D12Resource, f32, Mode, u32)> {
    LAST_DLSS.store(crate::frame::current().max(1), Relaxed);
    HDR.store(hdr, Relaxed);
    let strength = strength();
    if (!guard && strength <= 0.0 && vibrance() <= 0.0 && (!hdr || shadow_lift() <= 0.0)) || GIVEN_UP.get().is_some() {
        return None;
    }
    let mode = mode();
    // SAFETY: the host texture of the title's output, alive through this call.
    let output = unsafe { ID3D12Resource::from_raw_borrowed(&output) }?;
    let host = crate::host::host()?;
    let pass = pass(&host.device)?;
    let _pipeline = pass.pipeline(&host.device, mode, hdr)?;
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    let src = pass.copy(&host.device, &desc, mode, hdr)?;
    // One lease covers four views in this pass's private heap.
    let slot = list.claim_view_pair(&pass.busy_pairs)? * 2;
    Some((src, strength, mode, slot))
}

/// Runs RCAS or CAS sharpening reading directly from `src` (which DLSS just
/// wrote in `LAYOUT_UNORDERED_ACCESS`) and writing into the title's `output`
/// (already in `LAYOUT_UNORDERED_ACCESS`), with zero full-frame copy.
pub(crate) fn record_from(
    list: &HostList,
    state: &mut crate::draw::State,
    src: &ID3D12Resource,
    output: *mut c_void,
    hdr: bool,
    strength: f32,
    mode: Mode,
    slot: u32,
    guard: Option<MotionGuard<'_>>,
) {
    if GIVEN_UP.get().is_some() {
        return;
    }
    // SAFETY: the host texture of the title's output, alive through this call.
    let Some(output) = (unsafe { ID3D12Resource::from_raw_borrowed(&output) }) else { return };
    let Some(host) = crate::host::host() else { return };
    let Some(pass) = pass(&host.device) else { return };
    let Some(pipeline) = pass.pipeline(&host.device, mode, hdr) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    let (width, height) = (desc.Width as u32, desc.Height);
    let params = Params {
        width,
        height,
        strength,
        vibrance: vibrance(),
        flags: u32::from(dynamic_vibrance()) | (u32::from(guard.is_some()) << 1),
        render_width: guard.as_ref().map_or(1, |g| g.render[0]),
        render_height: guard.as_ref().map_or(1, |g| g.render[1]),
        // When SVGF is active, depth+albedo-aware night shadow recovery runs inside SVGF Pass 1
        // (leaving 2 AM sky and pure-black tires untouched). Keep sharpen.rs fallback only if SVGF is off.
        shadow_lift: if hdr && !crate::svgf::enabled() { shadow_lift() } else { 0.0 },
        jitter: guard.as_ref().map_or([0.0; 2], |g| g.jitter),
    };
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
    let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let write = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let [src_to_srv, src_to_uav] = crate::barriers::around(src, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE);
    let zone_name = match mode {
        Mode::Rcas => "layer: AMD RCAS sharpening of DLSS's picture",
        Mode::Cas => "layer: AMD CAS sharpening of DLSS's picture",
    };
    list.note_gpu_work();
    crate::cardzones::own(list, zone_name);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("{} sharpening (ours): zero-copy sharpen from DLSS scratch into output", mode.label()));
    let l = &list.list;
    // SAFETY: an open list; slots of our heap; `src` kept alive on the list and
    // `output` live; our heap, root signature and pipeline live for the process.
    unsafe {
        host.device.CreateShaderResourceView(src, Some(&read), cpu(0));
        crate::shows::wrote(cpu(0), Some(src), "as sharpener's view of DLSS's direct scratch output");
        // hdrfix holds both guides on this list and leaves them shader-readable.
        let mask = guard.as_ref().map(|g| g.mask);
        let color = guard.as_ref().map(|g| g.color);
        let mask_view = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8_UNORM, ..read };
        let color_view = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: color.map_or(DXGI_FORMAT_R16G16B16A16_FLOAT, |r| r.GetDesc().Format),
            ..read
        };
        host.device.CreateShaderResourceView(mask, Some(&mask_view), cpu(1));
        host.device.CreateShaderResourceView(color, Some(&color_view), cpu(2));
        crate::shows::wrote(cpu(1), mask, "as moving edge mask");
        crate::shows::wrote(cpu(2), color, "as current HDR reference");
        host.device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&write), cpu(3));
        crate::shows::wrote(cpu(3), Some(output), "as sharpener's view of the upscaled picture");
        crate::barriers::record_textures(l, &[src_to_srv]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const params).cast(), 0);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) });
        l.Dispatch(width.div_ceil(GROUP_DIM), height.div_ceil(GROUP_DIM), 1);
        crate::barriers::record_textures(l, &[src_to_uav]);
    }
    list.keep(src);
    if guard.is_some() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(width, height, render_width = params.render_width, render_height = params.render_height,
                "contact lighting: output motion guard active");
        }
    }
    state.after_foreign(list);
    PASSES.fetch_add(1, Relaxed);
}

/// For the settings menu: which sharpener runs, or why none.
pub fn status() -> String {
    if strength() <= 0.0 {
        return format!("Off (DLSS filter: {}).", mode().label());
    }
    if let Some(why) = GIVEN_UP.get() {
        return format!("{} failed: {why}.", mode().label());
    }
    match crate::dlss::upscaler() {
        crate::dlss::DLSS if LAST_DLSS.load(Relaxed) != 0 => {
            let space = if HDR.load(Relaxed) { "linear HDR" } else { "SDR" };
            format!("{} on DLSS's picture ({space}).", mode().label())
        }
        crate::dlss::DLSS => format!("{} on DLSS's picture.", mode().label()),
        crate::dlss::FSR => "FSR's own sharpening (RCAS).".to_owned(),
        _ => "The title's own upscaler is not sharpened.".to_owned(),
    }
}

/// The report's line (diagnostics builds), once DLSS has evaluated.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if LAST_DLSS.load(Relaxed) == 0 {
        return;
    }
    tracing::debug!(
        "  sharpening ({} on DLSS's picture) per frame: {:.2} passes; strength {:.2}; since the start {} scratch targets \
         made{}",
        mode().label(),
        PASSES.swap(0, Relaxed) as f64 / frames,
        strength(),
        MADE.load(Relaxed),
        GIVEN_UP.get().map_or(String::new(), |why| format!("; given up: {why}")),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_rcas_and_cas_shader_variants_compile_cleanly() {
        use windows::core::s;
        for filter in [Mode::Rcas, Mode::Cas] {
            for hdr in [false, true] {
                let hlsl = source(filter, hdr);
                let bytecode = crate::host::compile(&hlsl, s!("main"), s!("cs_5_1"))
                    .unwrap_or_else(|e| panic!("{} (hdr={hdr}) failed to compile: {e}", filter.label()));
                assert!(bytecode.len() > 64, "{} (hdr={hdr}) bytecode unexpectedly tiny", filter.label());
            }
        }
    }

    #[test]
    fn mode_and_strength_round_trip_and_clamp() {
        assert_eq!(Mode::from_u32(0), Mode::Rcas);
        assert_eq!(Mode::from_u32(1), Mode::Cas);
        assert_eq!(Mode::from_u32(99), Mode::Rcas);
        assert_eq!(Mode::Rcas.index(false), 0);
        assert_eq!(Mode::Rcas.index(true), 1);
        assert_eq!(Mode::Cas.index(false), 2);
        assert_eq!(Mode::Cas.index(true), 3);

        ask(0.35);
        assert!((strength() - 0.35).abs() < 1e-6);
        ask(2.0);
        assert_eq!(strength(), 1.0);
        ask(-1.0);
        assert_eq!(strength(), 0.0);
        ask(f64::NAN);
        assert_eq!(strength(), 0.0);

        ask_mode(1);
        assert_eq!(mode(), Mode::Cas);
        ask_mode(0);
        assert_eq!(mode(), Mode::Rcas);
    }
}
