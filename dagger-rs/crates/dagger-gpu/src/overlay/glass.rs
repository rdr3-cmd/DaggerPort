//! Real-time GPU Frosted-Glass (Glassmorphism) compositor for the F10 Control Center.
//!
//! Captures the live game pixels behind the panel's rectangle into a small scratch
//! backdrop texture, runs a 17-tap dual-ring frosted Gaussian blur with Apple VisionOS /
//! Fluent Acrylic optical vibrancy, Fresnel specular glass rim, soft floating drop shadow,
//! and composites the anti-aliased RGBA TrueType UI layer cleanly over it.
//! Zero cost when the F10 panel is hidden (`overlay::shown() == false`).

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use super::PictureRgba;

const GLASS_SHADER: &str = r#"
Texture2D<float4> backdrop : register(t0);
Texture2D<float4> uiLayer  : register(t1);
SamplerState linClamp : register(s0);

cbuffer GlassParams : register(b0) {
    float2 panelSize;    // full texture size (including shadow pad)
    float  padPx;        // outer drop-shadow margin in pixels
    float  radiusPx;     // rounded-corner radius in pixels
    float  blurPx;       // frosted blur radius in pixels
    float  paperWhite;   // HDR10 paper white nits
    uint   flags;        // bit 0: HDR10 PQ output, bit 1: scRGB linear output
    uint   _pad;
};

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint i : SV_VertexID) {
    VSOut o;
    o.uv = float2(float(i & 1u), float(i >> 1u)) * 2.0;
    o.pos = float4(o.uv.x * 2.0 - 1.0, 1.0 - o.uv.y * 2.0, 0.0, 1.0);
    return o;
}

float sdRoundBox(float2 p, float2 b, float r) {
    float2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float3 pq_to_srgb(float3 pq, float whiteNits) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-5);
    float3 lin2020 = pow(num / den, 1.0 / 0.1593017578125) * (10000.0 / max(whiteNits, 80.0));
    float3 lin709 = float3(
         1.6604910 * lin2020.r - 0.5876411 * lin2020.g - 0.0728499 * lin2020.b,
        -0.1245505 * lin2020.r + 1.1328999 * lin2020.g - 0.0083494 * lin2020.b,
        -0.0181508 * lin2020.r - 0.1005789 * lin2020.g + 1.1187297 * lin2020.b
    );
    return pow(saturate(lin709), 1.0 / 2.2);
}

float3 srgb_to_pq(float3 srgb, float whiteNits) {
    float3 lin709 = pow(saturate(srgb), 2.2);
    float3 lin2020 = float3(
        0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
        0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
        0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
    );
    float3 y = saturate(lin2020 * (whiteNits / 10000.0));
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}

float3 decode_back(float3 raw) {
    if ((flags & 1u) != 0u) return pq_to_srgb(raw, paperWhite);
    if ((flags & 2u) != 0u) return pow(saturate(raw), 1.0 / 2.2);
    return saturate(raw);
}

float3 encode_back(float3 srgb) {
    if ((flags & 1u) != 0u) return srgb_to_pq(srgb, paperWhite);
    if ((flags & 2u) != 0u) return pow(saturate(srgb), 2.2);
    return saturate(srgb);
}

float hash12(float2 p) {
    float3 p3 = frac(float3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return frac((p3.x + p3.y) * p3.z);
}

float4 ps_main(VSOut i) : SV_Target {
    float2 px = i.uv * panelSize;
    float2 center = panelSize * 0.5;
    float2 halfBox = max(panelSize * 0.5 - padPx, 1.0);
    float d = sdRoundBox(px - center, halfBox, radiusPx);

    float3 orig = decode_back(backdrop.SampleLevel(linClamp, i.uv, 0).rgb);

    // 1) Outside the rounded glass card: soft floating VisionOS drop shadow only.
    if (d > 1.2) {
        float2 shP = (px - center) - float2(0.0, padPx * 0.18);
        float ds = max(sdRoundBox(shP, halfBox, radiusPx), 0.0);
        float shadow = exp(-ds * (3.1 / max(padPx, 4.0))) * 0.58;
        float3 col = orig * (1.0 - shadow);
        return float4(encode_back(col), 1.0);
    }

    // 2) 17-tap dual-ring frosted-glass Gaussian backdrop blur (silky live acrylic blur!).
    float2 texel = 1.0 / max(panelSize, 1.0);
    float2 r1 = texel * (blurPx * 0.48);
    float2 r2 = texel * blurPx;
    static const float2 RING8[8] = {
        float2( 1.000,  0.000), float2( 0.707,  0.707),
        float2( 0.000,  1.000), float2(-0.707,  0.707),
        float2(-1.000,  0.000), float2(-0.707, -0.707),
        float2( 0.000, -1.000), float2( 0.707, -0.707)
    };
    float3 blurSum = orig * 0.16;
    float wSum = 0.16;
    [unroll] for (int k = 0; k < 8; ++k) {
        float3 s1 = decode_back(backdrop.SampleLevel(linClamp, saturate(i.uv + RING8[k] * r1), 0).rgb);
        float3 s2 = decode_back(backdrop.SampleLevel(linClamp, saturate(i.uv + float2(RING8[k].x * 0.92 - RING8[k].y * 0.38, RING8[k].x * 0.38 + RING8[k].y * 0.92) * r2), 0).rgb);
        blurSum += s1 * 0.070 + s2 * 0.035;
        wSum += 0.105;
    }
    float3 frosted = blurSum / wSum;

    // 3) Optical frosted-glass vibrancy + smoked obsidian-sapphire tint + specular diagonal sheen.
    float lum = dot(frosted, float3(0.2126, 0.7152, 0.0722));
    frosted = lerp(float3(lum, lum, lum), frosted, 1.22); // Acrylic vibrancy lift
    float gradT = saturate((px.y - padPx) / max(panelSize.y - 2.0 * padPx, 1.0));
    float3 tintTop = float3(0.055, 0.078, 0.135);
    float3 tintBot = float3(0.032, 0.045, 0.082);
    float3 glassTint = lerp(tintTop, tintBot, gradT);
    float3 glass = lerp(frosted, glassTint, 0.68);

    // Subtle diagonal ambient light reflection across upper-left glass surface + organic frost grain.
    float2 normP = (px - padPx) / max(panelSize - 2.0 * padPx, 1.0);
    float sheen = exp(-pow((normP.x * 0.55 + normP.y * 0.85) - 0.18, 2.0) * 14.0) * 0.052;
    float microFrost = (hash12(floor(px)) - 0.5) * 0.014;
    glass = saturate(glass + float3(0.75, 0.88, 1.0) * sheen + microFrost);

    // 4) Anti-aliased glass edge + luminous Fresnel specular bevel rim (bright top-left, subtle bottom-right).
    float insideMask = 1.0 - smoothstep(-0.75, 0.85, d);
    float rim = (1.0 - smoothstep(0.0, 1.65, abs(d))) * insideMask;
    float topLeftBias = saturate(1.25 - (normP.x * 0.55 + normP.y * 0.85));
    float3 rimColor = lerp(float3(0.30, 0.72, 0.92), float3(0.95, 0.98, 1.0), topLeftBias);
    glass = lerp(glass, rimColor, rim * lerp(0.18, 0.44, topLeftBias));

    // Outer 1px crisp dark hairline outside the bright specular bevel for razor separation on bright skies.
    float outerShadow = (1.0 - insideMask) * exp(-max(d, 0.0) * (3.1 / max(padPx, 4.0))) * 0.58;
    float3 baseOut = lerp(orig * (1.0 - outerShadow), glass, insideMask);

    // 5) Composite crisp RGBA UI layer (tabs, glowing selection capsule, value pills, blade emblem, TrueType text).
    float4 ui = uiLayer.SampleLevel(linClamp, i.uv, 0);
    float3 finalSrgb = lerp(baseOut, ui.rgb, saturate(ui.a * insideMask));
    return float4(encode_back(finalSrgb), 1.0);
}
"#;

const VIEW_SLOTS: u32 = 32; // 32 pairs of (backdrop, ui) = 64 descriptors

struct GlassPass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    psos: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 descriptors, root signatures, and PSOs are free-threaded.
unsafe impl Send for GlassPass {}
// SAFETY: as above.
unsafe impl Sync for GlassPass {}

fn pass(device: &ID3D12Device) -> Option<&'static GlassPass> {
    static PASS: OnceLock<Option<GlassPass>> = OnceLock::new();
    PASS.get_or_init(|| match GlassPass::new(device) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "glass overlay: pipeline unavailable, falling back to opaque copy");
            None
        }
    })
    .as_ref()
}

impl GlassPass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 2,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 8,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: live D3D12 device and valid stack descriptions.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEW_SLOTS * 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Self {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                psos: Mutex::default(),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut psos = self.psos.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pso)) = psos.iter().find(|m| m.0 == format.0) {
            return pso.clone();
        }
        let made = match self.make(device, format) {
            Ok(pso) => Some(pso),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, "glass overlay: PSO build failed");
                None
            }
        };
        psos.push((format.0, made.clone()));
        made
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> windows::core::Result<ID3D12PipelineState> {
        let vs = crate::host::compile(GLASS_SHADER, s!("vs_main"), s!("vs_5_1"))?;
        let ps = crate::host::compile(GLASS_SHADER, s!("ps_main"), s!("ps_5_1"))?;
        let code = |b: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() };
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: valid PSO description referencing live bytecode and root signature.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs),
                PS: code(&ps),
                BlendState: blend,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

struct GlassState {
    output: (u32, u32, i32),
    width: u32,
    height: u32,
    back_format: DXGI_FORMAT,
    number: u64,
    pad_px: f32,
    radius_px: f32,
    blur_px: f32,
    ui_tex: ID3D12Resource,
    backdrop_tex: ID3D12Resource,
    pending_upload: Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}

// SAFETY: guarded by `GLASS_STATE` mutex; D3D12 resources are thread-safe.
unsafe impl Send for GlassState {}

static GLASS_STATE: Mutex<Option<GlassState>> = Mutex::new(None);

fn make_tex(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    initial: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: standard default-heap 2D texture creation.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, initial, None, &mut res).ok()?;
    }
    let tex = res?;
    crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &tex);
    Some(tex)
}

fn barrier(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: caller ensures `res` lives through `ResourceBarrier`.
                pResource: ManuallyDrop::new(unsafe { std::mem::transmute_copy(res) }),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Uploads `pic` into GPU memory when changed and composites the frosted-glass F10 panel
/// centered onto `back` (entering and leaving `back` in `D3D12_RESOURCE_STATE_COPY_DEST`).
#[allow(clippy::too_many_arguments)]
pub(super) fn record_glass(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    back_w: u32,
    back_h: u32,
    number: u64,
    updated: Option<PictureRgba>,
    pad_px: f32,
    radius_px: f32,
    blur_px: f32,
) -> Option<ID3D12Resource> {
    let pass = pass(&host.device)?;
    let pso = pass.pipeline(&host.device, format)?;
    let mut guard = GLASS_STATE.lock().unwrap_or_else(|e| e.into_inner());

    if let Some(pic) = updated {
        let need_alloc = guard.as_ref().is_none_or(|s| {
            s.width != pic.width || s.height != pic.height || s.back_format != format
        });
        let pitch = (u64::from(pic.width) * 4).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
        let (upload_buf, data) = host.upload_buffer(crate::hostmem::Pool::Upload, pitch * u64::from(pic.height))?;
        for y in 0..pic.height as usize {
            let row = &pic.pixels[y * pic.width as usize..(y + 1) * pic.width as usize];
            // SAFETY: `data` holds `pitch * pic.height` writable bytes.
            unsafe {
                let dst = data.add(y * pitch as usize);
                std::ptr::copy_nonoverlapping(row.as_ptr().cast::<u8>(), dst, row.len() * 4);
            }
        }
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: pic.width,
                Height: pic.height,
                Depth: 1,
                RowPitch: pitch as u32,
            },
        };
        if need_alloc {
            let ui_tex = make_tex(
                &host.device,
                pic.width,
                pic.height,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            )?;
            let backdrop_tex = make_tex(
                &host.device,
                pic.width,
                pic.height,
                format,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            if let Some(old) = guard.replace(GlassState {
                output: (back_w, back_h, format.0),
                width: pic.width,
                height: pic.height,
                back_format: format,
                number,
                pad_px,
                radius_px,
                blur_px,
                ui_tex,
                backdrop_tex,
                pending_upload: Some((upload_buf, footprint)),
            }) {
                crate::host::drop_later(old);
            }
        } else if let Some(s) = guard.as_mut() {
            s.output = (back_w, back_h, format.0);
            s.number = number;
            s.pad_px = pad_px;
            s.radius_px = radius_px;
            s.blur_px = blur_px;
            s.pending_upload = Some((upload_buf, footprint));
        }
    }

    let s = guard.as_mut()?;
    if s.back_format != format || s.width > back_w || s.height > back_h {
        return None;
    }

    let x = (back_w - s.width) / 2;
    let y = (back_h - s.height) / 2;
    let mut keep_alive: Option<ID3D12Resource> = None;

    // SAFETY: valid D3D12 open list, live resources, and exact state transitions.
    unsafe {
        if let Some((up_buf, footprint)) = s.pending_upload.take() {
            list.ResourceBarrier(&[barrier(
                &s.ui_tex,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(s.ui_tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(up_buf.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            let _ = ManuallyDrop::into_inner(dst.pResource);
            let _ = ManuallyDrop::into_inner(src.pResource);
            list.ResourceBarrier(&[barrier(
                &s.ui_tex,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            )]);
            keep_alive = Some(up_buf);
        }

        // 1) Copy live game pixels behind the panel into `backdrop_tex`.
        list.ResourceBarrier(&[barrier(
            back,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let dst_b = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(s.backdrop_tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_b = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(back.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_box = D3D12_BOX { left: x, top: y, front: 0, right: x + s.width, bottom: y + s.height, back: 1 };
        list.CopyTextureRegion(&dst_b, 0, 0, 0, &src_b, Some(&src_box));
        let _ = ManuallyDrop::into_inner(dst_b.pResource);
        let _ = ManuallyDrop::into_inner(src_b.pResource);

        // 2) Transition `back` -> RENDER_TARGET, `backdrop_tex` -> PIXEL_SHADER_RESOURCE.
        list.ResourceBarrier(&[
            barrier(back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET),
            barrier(&s.backdrop_tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE),
        ]);

        // 3) Bind descriptors and draw frosted glass composite strictly into (x, y, w, h).
        let slot = (pass.next.fetch_add(1, Ordering::Relaxed) % VIEW_SLOTS) * 2;
        let cpu0 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot * pass.step) as usize };
        let cpu1 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + 1) * pass.step) as usize };
        let gpu0 = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
        let srv_desc = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
            },
        };
        host.device.CreateShaderResourceView(&s.backdrop_tex, Some(&srv_desc(format)), cpu0);
        host.device.CreateShaderResourceView(&s.ui_tex, Some(&srv_desc(DXGI_FORMAT_R8G8B8A8_UNORM)), cpu1);

        let rtv = host.rtv(0, Some(back), None);
        let hdr_pq = format == DXGI_FORMAT_R10G10B10A2_UNORM && crate::hdr::hdr_active();
        let scrgb = format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        let flags: u32 = u32::from(hdr_pq) | (u32::from(scrgb) << 1);
        let consts: [u32; 8] = [
            (s.width as f32).to_bits(),
            (s.height as f32).to_bits(),
            s.pad_px.to_bits(),
            s.radius_px.to_bits(),
            s.blur_px.to_bits(),
            crate::hdr::paper_white().to_bits(),
            flags,
            0,
        ];

        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pso);
        list.SetGraphicsRootDescriptorTable(0, gpu0);
        list.SetGraphicsRoot32BitConstants(1, consts.len() as u32, consts.as_ptr().cast(), 0);
        list.OMSetRenderTargets(1, Some(&rtv), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: x as f32,
            TopLeftY: y as f32,
            Width: s.width as f32,
            Height: s.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[RECT {
            left: x as i32,
            top: y as i32,
            right: (x + s.width) as i32,
            bottom: (y + s.height) as i32,
        }]);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list.DrawInstanced(3, 1, 0, 0);

        // 4) Restore states: `back` -> COPY_DEST, `backdrop_tex` -> COPY_DEST.
        list.ResourceBarrier(&[
            barrier(back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
            barrier(&s.backdrop_tex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
    }

    Some(keep_alive.unwrap_or_else(|| s.ui_tex.clone()))
}

pub(super) fn drawn_number(width: u32, height: u32, format: DXGI_FORMAT) -> u64 {
    let guard = GLASS_STATE.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .filter(|s| s.output == (width, height, format.0))
        .map_or(0, |s| s.number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_overlay_shaders_compile_cleanly() {
        let vs = crate::host::compile(GLASS_SHADER, s!("vs_main"), s!("vs_5_1")).expect("glass VS must compile");
        let ps = crate::host::compile(GLASS_SHADER, s!("ps_main"), s!("ps_5_1")).expect("glass PS must compile");
        assert!(!vs.is_empty());
        assert!(!ps.is_empty());
    }
}
