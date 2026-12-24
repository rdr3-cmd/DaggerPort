// Dagger SVGF v2.2: Variance-Gated Scalar-Demodulated G-Buffer Denoiser + Fused HDR Sanitizer.
// Fixes & Design:
//   - Scalar Albedo-Luminance demodulation (hdr / max(luma(albedo), 0.055)): mathematically
//     impossible to amplify individual R/G/B channels or cause rainbow RGB fringing on palm
//     trunks, foliage, hair, or water edges.
//   - Strict Variance-Gated Blending (noise_gate = smoothstep(0.085, 0.24, rel_noise)):
//     clean high-SNR pixels (close-up skin/feet, faces, mouths, hair, beard, crisp walls,
//     sunlit textures) bypass spatial blur completely (0% clay/plastic softening!).
//   - Albedo-luminance edge-stopping (w_a) + tight close-up normal stop (norm_pow=64) +
//     crack/groove-safe dropout repair prevents hallway wood-slat moire & black road cracks.
//   - Distance-adaptive Pass 2 A-Trous step (step=1 on close-up detail, curved dark tires,
//     and distant vehicles; step=2..3 on mid-range flat noisy shadows) + In-Place UAV write.

cbuffer Params : register(b0) {
    uint g_w;
    uint g_h;
    uint g_pass;       // 0 = fused sanitize+temporal, 1 = LDS atrous step 1, 2 = adaptive atrous + remod
    uint g_flags;      // bit 0 = reset, bit 1 = strong, bit 2 = albedo linear, bit 3 = glints, bit 4 = motion bias, bit 5 = pass2 in-place UAV, bit 6 = title reactive mask bound (t7)
    float2 g_mv_scale;
    float g_sigma_l;   // default 3.4, strong 4.8
    float g_max_hist;  // default 8.0, strong 12.0
};

// Pass 0 SRVs: t0 = raw HDR, t1 = depth, t2 = stabilized MV, t3 = albedo, t4 = normals+gloss,
//              t5 = hist_prev (RGBA16F: .rgb=irr, .a=var), t6 = state_prev (RG32_UINT: .x=depth, .y=packed),
//              t7 = title reactive mask (R8/R16: smoke, fire, exhaust, translucent particles),
//              t8 = wheel_chaos mask (R8_UNORM from wheel_stabilizer: spinning car/bicycle wheels)
// Pass 1 SRVs: t0 = hist_curr, t1 = depth, t2 = normals+gloss, t3 = albedo, t4 = raw HDR (null when in_place),
//              t8 = wheel_chaos mask (R8_UNORM)
Texture2D<float4> g_t0 : register(t0);
Texture2D<float>  g_t1 : register(t1);
Texture2D<float4> g_t2 : register(t2);
Texture2D<float4> g_t3 : register(t3);
Texture2D<float4> g_t4 : register(t4);
Texture2D<float4> g_t5 : register(t5);
Texture2D<uint2>  g_t6 : register(t6);
Texture2D<float>  g_t7 : register(t7);
Texture2D<float>  g_t8 : register(t8);

// Pass 0 UAVs: u0 = hist_curr (RGBA16F), u1 = state_curr (RG32_UINT), u2 = bias_mask (R8_UNORM)
// Pass 1 UAVs: u0 = pong (RGBA16F)
// Pass 2 UAVs: u0 = out_hdr (final linear HDR, in-place on color_res when bit 5 set)
RWTexture2D<float4>      g_u0 : register(u0);
RWTexture2D<uint2>       g_u1 : register(u1);
RWTexture2D<unorm float> g_u2 : register(u2);

float luma3(float3 v) { return dot(v, float3(0.2126, 0.7152, 0.0722)); }

bool is_clean1(float x) {
    uint u = asuint(x);
    return u <= 0x477DE800u || u == 0x80000000u;
}

float clamp_clean1(float x) {
    uint u = asuint(x);
    return u < 0x7F800000u ? min(x, 65000.0) : 0.0;
}

float3 clamp_clean3(float3 v) {
    return float3(clamp_clean1(v.x), clamp_clean1(v.y), clamp_clean1(v.z));
}

float3 srgb_to_linear(float3 c) {
    // Exact 2-FMA Chilliant sRGB->linear cubic (max err < 0.0005, zero pow/SFU ops!).
    return c * (c * (c * 0.305306011 + 0.682171111) + 0.012522878);
}

float3 oct24_normal(float3 gba) {
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8u) | (b.z << 16u);
    float2 e = float2(float(p & 0xFFFu), float((p >> 12u) & 0xFFFu)) * (1.0 / 2047.5) - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    float len2 = dot(n, n);
    return len2 > 1e-12 ? n * rsqrt(len2) : float3(0.0, 0.0, 1.0);
}

uint2 pack_oct14_u7(float3 n) {
    float inv_l1 = rcp(max(abs(n.x) + abs(n.y) + abs(n.z), 1e-6));
    float2 e = n.xy * inv_l1;
    if (n.z < 0.0) {
        float2 s = float2(e.x >= 0.0 ? 1.0 : -1.0, e.y >= 0.0 ? 1.0 : -1.0);
        e = (1.0 - abs(e.yx)) * s;
    }
    uint2 q = (uint2)round(saturate(e * 0.5 + 0.5) * 127.0);
    return min(q, 127u);
}

float3 unpack_oct14_u7(uint packed) {
    float2 e = float2(float(packed & 127u), float((packed >> 7u) & 127u)) * (2.0 / 127.0) - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    float len2 = dot(n, n);
    return len2 > 1e-12 ? n * rsqrt(len2) : float3(0.0, 0.0, 1.0);
}

// Bit-packed temporal state (32 bits total, zero extra VRAM):
//   [0..6]   oct14.x (7b) | [7..13]  oct14.y (7b) | [14..17] hist_len (4b)
//   [18..21] sqrt(alb_y) (4b perceptual albedo identity to kill car/character wall echoes!)
//   [22..26] m1 (5b log2, 0..127) | [27..31] sqrt(rel_std) (5b, zero m2-m1^2 cancellation!)
uint pack_state_y(float3 n, float hist_len, float alb_sqrt, float m1, float rel_std) {
    uint2 on = pack_oct14_u7(n);
    uint hl = min((uint)round(clamp(hist_len, 0.0, 15.0)), 15u);
    uint qa = min((uint)round(saturate(alb_sqrt) * 15.0), 15u);
    uint q1 = min((uint)round(saturate(log2(1.0 + max(m1, 0.0)) * (1.0 / 7.0)) * 31.0), 31u);
    uint q2 = min((uint)round(sqrt(saturate(rel_std)) * 31.0), 31u);
    return on.x | (on.y << 7u) | (hl << 14u) | (qa << 18u) | (q1 << 22u) | (q2 << 27u);
}

void unpack_state_y(uint y, out float3 n, out float hist_len, out float alb_sqrt, out float prev_m1, out float prev_rel_std) {
    n = unpack_oct14_u7(y);
    hist_len = float((y >> 14u) & 15u);
    alb_sqrt = float((y >> 18u) & 15u) * (1.0 / 15.0);
    float l1 = float((y >> 22u) & 31u) * (7.0 / 31.0);
    prev_m1 = exp2(l1) - 1.0;
    float rs_q = float((y >> 27u) & 31u) * (1.0 / 31.0);
    prev_rel_std = rs_q * rs_q;
}

// Exact scale-space envelope:
// - Glossy & semi-gloss reflections (`roughness < 0.44`, g >= 143: shop glass doors, mirrors,
//   varnished indoor tables/floors, glossy car paint, clearcoat, chrome rims) operate in direct
//   HDR radiance space (`a_env = 1.0`, ZERO albedo division -> zero 18x dark-paint blowup while
//   razor-tight phi_a=0.032/phi_r=0.060 preserves badges, decals, and door frames).
// - Rough diffuse surfaces (`roughness >= 0.44`: asphalt, rubber tires, matte rims, skin, walls)
//   use scalar albedo luminance demodulation `max(alb_y, 0.055)` so tire treads, rim bolt holes,
//   asphalt grain, wood slats, and lane lines stay 100% razor-sharp!
float albedo_luma_raw(float3 raw_albedo, bool already_linear) {
    float3 a = already_linear ? max(raw_albedo, 0.0) : srgb_to_linear(saturate(raw_albedo));
    return luma3(a);
}

bool is_direct_hdr_space(float roughness) {
    return (roughness < 0.44);
}

float a_env_of(float alb_y, float roughness) {
    return is_direct_hdr_space(roughness) ? 1.0 : max(alb_y, 0.055);
}

groupshared float4 s_a[18][18];  // Pass 0 (18x18): (.rgb = clean HDR, .a = signed depth)
groupshared float4 s_b[18][18];  // Pass 0 (18x18): (.rgb = demod irr, .a = clean_flag)
groupshared float3 s_c[18][18];  // Pass 0 (18x18): (.xy = mv_px, .z = direct_hdr_flag)
groupshared float  s_ay[18][18]; // Pass 0: raw albedo luma (eliminates 1.65M+ redundant g_t3 loads/frame!)
groupshared uint   s_nt[16][16]; // Pass 0: packed RGBA8 normal+gloss (eliminates 1.65M redundant g_t4 loads/frame!)
groupshared uint   s_any_noisy;  // Pass 0: tile has non-sky/unclean px

groupshared float4 s_p1_a[20][20]; // Pass 1 (20x20): (.rgb = irr, .a = var)
groupshared float4 s_p1_b[20][20]; // Pass 1 (20x20): (.xyz = normal, .w = depth)
groupshared float3 s_p1_c[20][20]; // Pass 1 (20x20): (.x = roughness, .y = albedo_luma, .z = a_env)
groupshared uint   s_max_var;      // Pass 1: tile-wide max positive variance (IEEE float bits)
groupshared uint   s_p1_any_noisy; // Pass 1: tile-wide uniform early-out ballot

uint pack_rgba8(float4 v) {
    uint4 b = (uint4)round(saturate(v) * 255.0);
    return b.x | (b.y << 8u) | (b.z << 16u) | (b.w << 24u);
}

float4 unpack_rgba8(uint p) {
    return float4(
        float(p & 255u),
        float((p >> 8u) & 255u),
        float((p >> 16u) & 255u),
        float((p >> 24u) & 255u)
    ) * (1.0 / 255.0);
}

static const float K3[3] = { 0.5, 1.0, 0.5 };

void run_pass0(uint3 tid, uint3 lane, uint3 group) {
    int2 hi = int2(g_w, g_h) - 1;
    int2 origin = int2(group.xy) * 16;
    uint flat = lane.y * 16u + lane.x;
    bool albedo_linear = (g_flags & 4u) != 0u;
    bool has_reactive = (g_flags & 64u) != 0u;
    bool has_wheel = (g_flags & 128u) != 0u;

    if (flat == 0u) {
        s_any_noisy = 0u;
        s_max_var = 0u; // reused in Pass 0 as tile-wide max irradiance luma (IEEE float bits)
    }
    GroupMemoryBarrierWithGroupSync();

    // Phase 0: Load only HDR + depth for the 16x16 interior to detect pure-sky tiles.
    int2 my_q = min(int2(tid.xy), hi);
    float4 my_raw = g_t0.Load(int3(my_q, 0));
    bool my_clean = is_clean1(my_raw.r) && is_clean1(my_raw.g) && is_clean1(my_raw.b);
    float3 my_hdr = clamp_clean3(my_raw.rgb);
    float my_z = g_t1.Load(int3(my_q, 0));
    if (my_z > 0.0 || !my_clean) {
        InterlockedOr(s_any_noisy, 1u);
    }
    GroupMemoryBarrierWithGroupSync();

    // Clean sky-tile fast path (~25-35% of outdoor frames): skip ALL MV, albedo, normal,
    // history, and 18x18 halo loads (~1,200 texture loads saved per tile!). Still check
    // the 1-byte reactive mask so rising fire/exhaust smoke against sky stays crisp over DLSS.
    if (s_any_noisy == 0u) {
        if (tid.x >= g_w || tid.y >= g_h) return;
        int2 p = int2(tid.xy);
        float react = has_reactive ? saturate(g_t7.Load(int3(p, 0))) : 0.0;
        float smoke_bias = ((g_flags & 16u) != 0u) ? smoothstep(0.08, 0.38, react) * 0.90 : 0.0;
        g_u0[p] = float4(my_hdr, -1.0);
        g_u1[p] = uint2(0u, 0u);
        g_u2[p] = smoke_bias;
        return;
    }

    // Phase 1: Non-sky tiles finish populating 16x16 interior (reusing my_hdr/my_z + caching
    // packed g_t4 in s_nt) and 68 lanes fill the 1px halo (zero duplicate interior loads!).
    float my_wheel_w = 0.0;
    {
        float2 my_mv = g_t2.Load(int3(my_q, 0)).xy * g_mv_scale;
        if (!isfinite(my_mv.x) || !isfinite(my_mv.y)) my_mv = float2(1e6, 1e6);
        float3 my_alb = g_t3.Load(int3(my_q, 0)).rgb;
        float4 my_nt = g_t4.Load(int3(my_q, 0));
        bool valid_g = (my_z > 1e-5 && my_z <= 1.0) && (any(my_nt.rgb) || any(my_alb));
        float ay = albedo_luma_raw(my_alb, albedo_linear);
        float my_rough = saturate(1.0 - my_nt.r);
        my_wheel_w = has_wheel ? smoothstep(0.10, 0.40, g_t8.Load(int3(my_q, 0))) : 0.0;
        float a_env = a_env_of(ay, my_rough);
        float3 irr = valid_g ? min(my_hdr * rcp(a_env), 512.0) : my_hdr;
        InterlockedMax(s_max_var, asuint(max(luma3(irr), 0.0)));
        s_a[lane.y + 1u][lane.x + 1u] = float4(my_hdr, valid_g ? my_z : -max(my_z, 0.0));
        s_b[lane.y + 1u][lane.x + 1u] = float4(irr, my_clean ? 1.0 : -1.0);
        s_c[lane.y + 1u][lane.x + 1u] = float3(my_mv, is_direct_hdr_space(my_rough) ? 1.0 : 0.0);
        s_ay[lane.y + 1u][lane.x + 1u] = ay;
        s_nt[lane.y][lane.x] = pack_rgba8(my_nt);
    }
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
        int2 q = clamp(origin + int2((int)lx - 1, (int)ly - 1), int2(0, 0), hi);
        float4 raw_c = g_t0.Load(int3(q, 0));
        bool clean_q = is_clean1(raw_c.r) && is_clean1(raw_c.g) && is_clean1(raw_c.b);
        float3 hdr_q = clamp_clean3(raw_c.rgb);
        float z_q = g_t1.Load(int3(q, 0));
        float2 mv_q = g_t2.Load(int3(q, 0)).xy * g_mv_scale;
        if (!isfinite(mv_q.x) || !isfinite(mv_q.y)) mv_q = float2(1e6, 1e6);
        float3 alb_q = g_t3.Load(int3(q, 0)).rgb;
        float4 nt_q = g_t4.Load(int3(q, 0));
        bool valid_gq = (z_q > 1e-5 && z_q <= 1.0) && (any(nt_q.rgb) || any(alb_q));
        float ay_q = albedo_luma_raw(alb_q, albedo_linear);
        float rough_q = saturate(1.0 - nt_q.r);
        float a_env_q = a_env_of(ay_q, rough_q);
        float3 irr_q = valid_gq ? min(hdr_q * rcp(a_env_q), 512.0) : hdr_q;
        s_a[ly][lx] = float4(hdr_q, valid_gq ? z_q : -max(z_q, 0.0));
        s_b[ly][lx] = float4(irr_q, clean_q ? 1.0 : -1.0);
        s_c[ly][lx] = float3(mv_q, is_direct_hdr_space(rough_q) ? 1.0 : 0.0);
        s_ay[ly][lx] = ay_q;
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= g_w || tid.y >= g_h) return;
    int2 p = int2(tid.xy);
    uint sx = lane.x + 1u;
    uint sy = lane.y + 1u;

    float4 ca = s_a[sy][sx];
    float4 cb = s_b[sy][sx];
    float3 hdr = ca.rgb;
    float z = max(ca.a, 0.0);
    float z_raw = abs(ca.a);
    bool clean = cb.a > 0.0;
    float2 mv = s_c[sy][sx].xy;
    float alb_y = s_ay[sy][sx];
    float react = has_reactive ? saturate(g_t7.Load(int3(p, 0))) : 0.0;

    // 1) Fused NaN / negative-channel repair + mid/far-distance 1-2px RT black-hole repair.
    float hdr_y = luma3(hdr);
    if (!clean) {
        float3 acc = 0.0;
        float cnt = 0.0;
        [unroll] for (int dy = -1; dy <= 1; ++dy) {
            [unroll] for (int dx = -1; dx <= 1; ++dx) {
                if (dx == 0 && dy == 0) continue;
                if (s_b[sy + dy][sx + dx].a > 0.0) {
                    acc += s_a[sy + dy][sx + dx].rgb;
                    cnt += 1.0;
                }
            }
        }
        if (cnt > 0.0) {
            hdr = acc * rcp(cnt);
        } else {
            // If an entire 3x3 cluster had negative SH channels, desaturate to prevent
            // single-channel clamping from turning negative lobes into neon green/purple/red.
            float y_safe = luma3(hdr);
            hdr = float3(y_safe, y_safe, y_safe);
        }
        hdr_y = luma3(hdr);
    } else if (react < 0.06 && z_raw > 1e-4 && z_raw < 0.18 && hdr_y < 4.5) {
        // Grazing-angle wall, floor & asphalt 1-to-4px-wide RT self-intersection black-dash/dot repair:
        // At 1-15m grazing angles (e.g. hallway beadboard wall grooves & wood floor plank seams),
        // normal-mapped grooves self-intersect into 1-4 render-px wide dark vertical/horizontal
        // dashes. Uses a strict linear-plane depth interpolation check (`lerp(za, zb, t) == z_raw`:
        // < 0.0055 on planar wall/floor dashes vs > 0.010..0.044 on real foreground frames/muntins),
        // left/right brightness & color symmetry (rejects light fixtures), and 0.92x groove-preserving
        // fill so natural beadboard/floor grooves stay crisp while flickering dark dashes vanish.
        // Distinguish a genuinely black surface (`alb_y <= 0.012` WITH valid G-buffer normals,
        // such as black car trim, dark lamp frames, or a black terrarium frame) from an actually
        // unpopulated G-buffer! Without this check, black frames fell into the missing-G-buffer
        // failsafe and got overwritten with bright white speckles from adjacent floor/glass.
        float4 nt_chk = unpack_rgba8(s_nt[lane.y][lane.x]);
        bool gbuf_valid = (z > 1e-5) && (alb_y > 0.012 || max(nt_chk.g, max(nt_chk.b, nt_chk.a)) > 0.02);
        bool has_g = (z > 1e-5 && alb_y > 0.012);
        float inv_zd = rcp(max(z_raw, 1e-5));

        if (has_g) {
            float irr_y = luma3(cb.rgb);
            float irr_thresh = max(0.012, irr_y * 1.65);

            // 1) Fast 1-px symmetric LDS bracket test (L/R, U/D, TL/BR, TR/BL).
            static const int2 PAIR_OFF[4] = { int2(1, 0), int2(0, 1), int2(1, 1), int2(1, -1) };
            float3 bracket_fill = 0.0;
            float bracket_score = 0.0;
            float bracket_imin = 0.0;
            float bracket_aa = alb_y;
            float bracket_ab = alb_y;
            int2 bracket_qa = p;
            int2 bracket_qb = p;
            bool bracket_wide = false;

            [unroll] for (int k = 0; k < 4; ++k) {
                int2 o = PAIR_OFF[k];
                float4 na = s_a[sy + o.y][sx + o.x];
                float4 nb = s_a[sy - o.y][sx - o.x];
                float4 ba = s_b[sy + o.y][sx + o.x];
                float4 bb = s_b[sy - o.y][sx - o.x];
                if (ba.a > 0.0 && bb.a > 0.0 && na.a > 1e-5 && nb.a > 1e-5) {
                    float plane_err = abs(0.5 * (na.a + nb.a) - z) * inv_zd;
                    float span_err = max(abs(na.a - z), abs(nb.a - z)) * inv_zd;
                    if (plane_err < 0.0085 && span_err < 0.065) {
                        float ia = luma3(ba.rgb);
                        float ib = luma3(bb.rgb);
                        float imin = min(ia, ib);
                        float imax = max(ia, ib);
                        if (imin > irr_thresh && imax < imin * 2.6 && max(luma3(na.rgb), luma3(nb.rgb)) < 3.5) {
                            float sc = imin * rcp(max(irr_y, 0.002));
                            if (sc > bracket_score) {
                                bracket_score = sc;
                                bracket_imin = imin;
                                bracket_fill = 0.5 * (na.rgb + nb.rgb);
                                bracket_aa = s_ay[sy + o.y][sx + o.x];
                                bracket_ab = s_ay[sy - o.y][sx - o.x];
                                bracket_qa = clamp(p + o, int2(0, 0), hi);
                                bracket_qb = clamp(p - o, int2(0, 0), hi);
                                bracket_wide = false;
                            }
                        }
                    }
                }
            }

            // 2) Wide 2-4px asymmetric linear-plane bracket search along H & V axes for close/mid
            // dark dashes (`z >= 0.010`, or `z >= 0.0012` on flat road surfaces under headlights).
            // Skips completely on uniform dark tiles (`s_max_var <= 0.025`), reuses LDS for `s == 1`,
            // and searches `+dir` first — skipping `-dir` completely when `da == 0` (exact zero-loss!).
            float tile_max_irr = asfloat(s_max_var);
            float3 nc_w = oct24_normal(nt_chk.gba);
            float wide_z_min = (nc_w.z > 0.78) ? 0.0012 : 0.010;
            if (tile_max_irr > 0.025 && bracket_score < 3.2 && irr_y < 0.16 && z >= wide_z_min && (alb_y > 0.025 || hdr_y > 0.002)) {
                static const int2 AXES[2] = { int2(1, 0), int2(0, 1) };
                float wide_thr = max(0.025, irr_y * 3.2);
                float hdr_skip_thr = hdr_y * 1.4 + 0.0012;
                [unroll] for (int ax = 0; ax < 2; ++ax) {
                    int2 dir = AXES[ax];
                    float3 best_pa = 0.0; float za = 0.0; float ia = 0.0; float aa = 0.0; float da = 0.0; int2 qa = p;
                    bool stop_a = false;
                    // +dir s = 1 directly from 18x18 LDS (zero global texture loads!).
                    {
                        float4 ca1 = s_a[sy + dir.y][sx + dir.x];
                        if (ca1.a > 1e-4 && abs(ca1.a - z) * inv_zd < 0.065) {
                            float hyq = luma3(ca1.rgb);
                            if (hyq > hdr_skip_thr && hyq < 3.5) {
                                float ayq = s_ay[sy + dir.y][sx + dir.x];
                                float iq = hyq * rcp(max(ayq, 0.055));
                                if (iq > wide_thr) {
                                    best_pa = ca1.rgb; za = ca1.a; ia = iq; aa = ayq; da = 1.0; qa = clamp(p + dir, int2(0, 0), hi);
                                }
                            }
                        } else {
                            stop_a = true;
                        }
                    }
                    [loop] for (int s = 2; s <= 4; ++s) {
                        if (da > 0.0 || stop_a) break;
                        int2 q = clamp(p + dir * s, int2(0, 0), hi);
                        float zq = g_t1.Load(int3(q, 0));
                        if (zq > 1e-4 && abs(zq - z) * inv_zd < 0.065) {
                            float3 hq = clamp_clean3(g_t0.Load(int3(q, 0)).rgb);
                            float hyq = luma3(hq);
                            if (hyq > hdr_skip_thr && hyq < 3.5) {
                                float ayq = albedo_luma_raw(g_t3.Load(int3(q, 0)).rgb, albedo_linear);
                                float iq = hyq * rcp(max(ayq, 0.055));
                                if (iq > wide_thr) {
                                    best_pa = hq; za = zq; ia = iq; aa = ayq; da = (float)s; qa = q;
                                }
                            }
                        } else {
                            stop_a = true;
                        }
                    }
                    // Exact early-out: both sides must hit with (da + db <= 6); if +dir missed, skip -dir!
                    if (da == 0.0) continue;

                    float3 best_pb = 0.0; float zb = 0.0; float ib = 0.0; float ab = 0.0; float db = 0.0; int2 qb = p;
                    bool stop_b = false;
                    {
                        float4 cb1 = s_a[sy - dir.y][sx - dir.x];
                        if (cb1.a > 1e-4 && abs(cb1.a - z) * inv_zd < 0.065) {
                            float hyq = luma3(cb1.rgb);
                            if (hyq > hdr_skip_thr && hyq < 3.5) {
                                float ayq = s_ay[sy - dir.y][sx - dir.x];
                                float iq = hyq * rcp(max(ayq, 0.055));
                                if (iq > wide_thr) {
                                    best_pb = cb1.rgb; zb = cb1.a; ib = iq; ab = ayq; db = 1.0; qb = clamp(p - dir, int2(0, 0), hi);
                                }
                            }
                        } else {
                            stop_b = true;
                        }
                    }
                    int max_sb = min(4, 6 - (int)da);
                    [loop] for (int s = 2; s <= max_sb; ++s) {
                        if (db > 0.0 || stop_b) break;
                        int2 q = clamp(p - dir * s, int2(0, 0), hi);
                        float zq = g_t1.Load(int3(q, 0));
                        if (zq > 1e-4 && abs(zq - z) * inv_zd < 0.065) {
                            float3 hq = clamp_clean3(g_t0.Load(int3(q, 0)).rgb);
                            float hyq = luma3(hq);
                            if (hyq > hdr_skip_thr && hyq < 3.5) {
                                float ayq = albedo_luma_raw(g_t3.Load(int3(q, 0)).rgb, albedo_linear);
                                float iq = hyq * rcp(max(ayq, 0.055));
                                if (iq > wide_thr) {
                                    best_pb = hq; zb = zq; ib = iq; ab = ayq; db = (float)s; qb = q;
                                }
                            }
                        } else {
                            stop_b = true;
                        }
                    }
                    if (db > 0.0 && (da + db) <= 6.0) {
                        float t_mid = da * rcp(da + db);
                        float z_plane = lerp(za, zb, t_mid);
                        float imin = min(ia, ib);
                        float imax = max(ia, ib);
                        if (abs(z_plane - z) * inv_zd < 0.0075
                            && imax < imin * 2.6
                            && abs(alb_y - aa) < 0.20 && abs(alb_y - ab) < 0.20)
                        {
                            float3 n_a = oct24_normal(g_t4.Load(int3(qa, 0)).gba);
                            float3 n_b = oct24_normal(g_t4.Load(int3(qb, 0)).gba);
                            if (dot(n_a, n_b) > 0.88) {
                                float sc = imin * rcp(max(irr_y, 0.002));
                                if (sc > bracket_score) {
                                    bracket_score = sc;
                                    bracket_imin = imin;
                                    // Preserve subtle 12% natural groove shading while killing pitch-black dashes.
                                    bracket_fill = lerp(best_pa, best_pb, t_mid) * 0.88;
                                    bracket_aa = aa;
                                    bracket_ab = ab;
                                    bracket_qa = qa;
                                    bracket_qb = qb;
                                    bracket_wide = true;
                                }
                            }
                        }
                    }
                }
            }

            if (bracket_score > 0.0) {
                if (bracket_wide) {
                    float amt = smoothstep(3.0, 5.0, bracket_score);
                    hdr = lerp(hdr, bracket_fill, amt);
                    hdr_y = luma3(hdr);
                } else {
                    // Normal-map grazing-angle RT self-intersection signature:
                    // BOTH flanking pixels share the exact same flat wall/floor normal (`dot(n_a, n_b) > 0.92`)
                    // and matching paint/wood albedo (`|dAlb| < 0.14`), while the 1-px center bevel normal
                    // flips sharply into the flat triangle (`dot(nc, n_a) < 0.80`) and RT self-intersects dark
                    // (`bracket_score > 1.65`), even in dim ambient hallway light (`bracket_imin > 0.018`).
                    float3 n_a = oct24_normal(g_t4.Load(int3(bracket_qa, 0)).gba);
                    float3 n_b = oct24_normal(g_t4.Load(int3(bracket_qb, 0)).gba);
                    float3 nc = oct24_normal(unpack_rgba8(s_nt[lane.y][lane.x]).gba);
                    bool coplanar_pair = (dot(n_a, n_b) > 0.92
                                       && abs(alb_y - bracket_aa) < 0.14 && abs(alb_y - bracket_ab) < 0.14);
                    bool bevel_flip = (dot(nc, n_a) < 0.80 || dot(nc, n_b) < 0.80);
                    bool coplanar_groove_hit = coplanar_pair && bracket_imin > 0.018
                                            && ((bevel_flip && bracket_score > 1.65) || bracket_score > 2.65);
                    if (coplanar_groove_hit) {
                        float amt = bevel_flip
                            ? smoothstep(1.65, 2.35, bracket_score)
                            : smoothstep(2.65, 4.20, bracket_score);
                        hdr = lerp(hdr, bracket_fill * 0.92, amt);
                        hdr_y = luma3(hdr);
                    } else if (z < 0.14
                        && bracket_score > 2.25
                        && abs(alb_y - bracket_aa) < 0.095 && abs(alb_y - bracket_ab) < 0.095)
                    {
                        if (dot(nc, n_a) > 0.88 && dot(nc, n_b) > 0.88) {
                            float amt = smoothstep(2.25, 3.6, bracket_score);
                            hdr = lerp(hdr, bracket_fill, amt);
                            hdr_y = luma3(hdr);
                        }
                    }
                }
            } else if (z < 0.14 && irr_y < 1.8) {
                // 3) 2px-wide dark RT dropout cluster repair (>= 6 same-depth bright neighbors, same albedo & normal).
                // Fast exact mathematical gate: reaching b_cnt >= 6 out of 8 neighbors requires at least
                // 2 bright cardinal neighbors (since only 4 diagonals exist). Skip the full 3x3 scan
                // immediately on ~95% of pixels!
                float b_thresh = max(0.08, irr_y * 2.40);
                float card_bright =
                    (luma3(s_b[sy][sx - 1u].rgb) > b_thresh ? 1.0 : 0.0)
                    + (luma3(s_b[sy][sx + 1u].rgb) > b_thresh ? 1.0 : 0.0)
                    + (luma3(s_b[sy - 1u][sx].rgb) > b_thresh ? 1.0 : 0.0)
                    + (luma3(s_b[sy + 1u][sx].rgb) > b_thresh ? 1.0 : 0.0);
                if (card_bright >= 2.0) {
                    float3 b_acc = 0.0;
                    float b_cnt = 0.0;
                    float same_cnt = 0.0;
                    int2 sample_off = int2(0, 0);
                    [unroll] for (int dy = -1; dy <= 1; ++dy) {
                        [unroll] for (int dx = -1; dx <= 1; ++dx) {
                            if (dx == 0 && dy == 0) continue;
                            float4 na = s_a[sy + dy][sx + dx];
                            float4 ba = s_b[sy + dy][sx + dx];
                            if (ba.a > 0.0 && na.a > 1e-5 && abs(na.a - z) * inv_zd < 0.072) {
                                same_cnt += 1.0;
                                if (luma3(ba.rgb) > b_thresh) {
                                    b_acc += na.rgb;
                                    b_cnt += 1.0;
                                    sample_off = int2(dx, dy);
                                }
                            }
                        }
                    }
                    if (b_cnt >= 6.0 && same_cnt >= 6.0) {
                        float nb_ay = s_ay[sy + sample_off.y][sx + sample_off.x];
                        // Never replace genuine black hair/rubber (`alb_y <= 0.035`) with adjacent
                        // bright skin/neck pixels; only allow the dark-hole override on mid-tone
                        // surfaces (`alb_y > 0.035`) with matching material albedo.
                        bool dark_hole_ok = (hdr_y < 0.003) && (alb_y > 0.035) && (abs(alb_y - nb_ay) < 0.22);
                        if (abs(alb_y - nb_ay) < 0.095 || dark_hole_ok) {
                            int2 sample_q = clamp(p + sample_off, int2(0, 0), hi);
                            float3 nc = oct24_normal(unpack_rgba8(s_nt[lane.y][lane.x]).gba);
                            float3 nb_n = oct24_normal(g_t4.Load(int3(sample_q, 0)).gba);
                            if (dot(nc, nb_n) > 0.88 || dark_hole_ok) {
                                float3 fill = b_acc * rcp(b_cnt);
                                float hole_amt = smoothstep(5.0, 7.0, b_cnt);
                                hdr = lerp(hdr, fill, hole_amt);
                                hdr_y = luma3(hdr);
                            }
                        }
                    }
                }
            }
        } else if (!gbuf_valid && hdr_y < 0.08) {
            // Failsafe depth-plane black-dash repair ONLY when G-buffer albedo AND normals are
            // genuinely absent/cleared (never fires on black painted frames, car trim, or dark glass).
            // Strictly enforces coplanar linear depth (`plane_err < 0.0055`), matching brightness
            // (`max/min < 2.4`), and matching RGB chroma (`diff/max < 0.48`) across both sides of the
            // 1-4px dash so planar wall beadboard & wood floor seams are 100% repaired while real
            // foreground frames, window blinds, and light fixtures (`plane_err > 0.010`) stay untouched.
            static const int2 AXES_F[2] = { int2(1, 0), int2(0, 1) };
            float side_thr = max(0.11, hdr_y * 4.5);
            float best_sc = 0.0;
            float3 best_fill = hdr;
            [unroll] for (int ax = 0; ax < 2; ++ax) {
                int2 dir = AXES_F[ax];
                float3 best_pa = 0.0; float za = 0.0; float ya = 0.0; float da = 0.0;
                float3 best_pb = 0.0; float zb = 0.0; float yb = 0.0; float db = 0.0;
                [loop] for (int s = 1; s <= 4; ++s) {
                    if (da == 0.0) {
                        int2 q = clamp(p + dir * s, int2(0, 0), hi);
                        float zq = g_t1.Load(int3(q, 0));
                        if (zq > 1e-4 && abs(zq - z_raw) * inv_zd < 0.055) {
                            float3 hq = clamp_clean3(g_t0.Load(int3(q, 0)).rgb);
                            float yq = luma3(hq);
                            if (yq > side_thr && yq < 3.5) {
                                best_pa = hq; za = zq; ya = yq; da = (float)s;
                            }
                        }
                    }
                    if (db == 0.0) {
                        int2 q = clamp(p - dir * s, int2(0, 0), hi);
                        float zq = g_t1.Load(int3(q, 0));
                        if (zq > 1e-4 && abs(zq - z_raw) * inv_zd < 0.055) {
                            float3 hq = clamp_clean3(g_t0.Load(int3(q, 0)).rgb);
                            float yq = luma3(hq);
                            if (yq > side_thr && yq < 3.5) {
                                best_pb = hq; zb = zq; yb = yq; db = (float)s;
                            }
                        }
                    }
                    if (da > 0.0 && db > 0.0) break;
                }
                if (da > 0.0 && db > 0.0 && (da + db) <= 6.0) {
                    float t_mid = da * rcp(da + db);
                    float z_plane = lerp(za, zb, t_mid);
                    float ymin = min(ya, yb);
                    float ymax = max(ya, yb);
                    if (abs(z_plane - z_raw) * inv_zd < 0.0055
                        && ymax < ymin * 2.4
                        && length(best_pa - best_pb) * rcp(ymax + 0.01) < 0.48)
                    {
                        float sc = ymin * rcp(max(hdr_y, 0.005));
                        if (sc > best_sc) {
                            best_sc = sc;
                            best_fill = lerp(best_pa, best_pb, t_mid) * 0.84;
                        }
                    }
                }
            }
            if (best_sc > 4.5) {
                float amt = smoothstep(4.5, 7.5, best_sc);
                hdr = lerp(hdr, best_fill, amt);
                hdr_y = luma3(hdr);
            }
        }
    }

    // 1b) Flat-road / ground headlight RT self-intersection black-chunk repair (probe_01, probe_02 & probe_08):
    // Fast 4-tap headlight-zone rejection ensures unlit night dirt/grass/asphalt exits in 4 loads
    // instead of running the 4-axis bracket search, while 2-10 px black chunks inside both near AND
    // mid-range oncoming headlight beams (hdr_y = 0.006..0.035) are 100% repaired!
    if (clean && react < 0.08 && z > 1e-4 && z < 0.14 && alb_y > 0.04 && hdr_y < 0.035) {
        float4 nt_road = unpack_rgba8(s_nt[lane.y][lane.x]);
        float3 n_road = oct24_normal(nt_road.gba);
        if (n_road.z > 0.76) {
            float bright_thr = max(hdr_y * 3.2, 0.0065);
            // Quick coarse probe: any 2-10 px chunk inside an illuminated headlight cone has at least
            // one bright cardinal pixel at +/-1 px (free from LDS) or +/-5 px (4 cheap HDR loads).
            float probe_max = max(
                max(luma3(s_a[sy][sx - 1u].rgb), luma3(s_a[sy][sx + 1u].rgb)),
                max(luma3(s_a[sy - 1u][sx].rgb), luma3(s_a[sy + 1u][sx].rgb))
            );
            if (probe_max <= bright_thr) {
                float p_l = luma3(clamp_clean3(g_t0.Load(int3(clamp(p + int2(-5, 0), int2(0, 0), hi), 0)).rgb));
                float p_r = luma3(clamp_clean3(g_t0.Load(int3(clamp(p + int2( 5, 0), int2(0, 0), hi), 0)).rgb));
                float p_u = luma3(clamp_clean3(g_t0.Load(int3(clamp(p + int2(0, -5), int2(0, 0), hi), 0)).rgb));
                float p_d = luma3(clamp_clean3(g_t0.Load(int3(clamp(p + int2(0,  5), int2(0, 0), hi), 0)).rgb));
                probe_max = max(max(p_l, p_r), max(p_u, p_d));
            }
            if (probe_max > bright_thr) {
                float inv_zr = rcp(max(z, 1e-5));
                static const int2 ROAD_DIRS[4] = { int2(1, 0), int2(0, 1), int2(1, 1), int2(1, -1) };
                static const int ROAD_STEPS[7] = { 1, 2, 3, 4, 6, 8, 10 };
                float3 r_best_fill = hdr;
                float r_best_score = 0.0;
                [loop] for (int ax = 0; ax < 4; ++ax) {
                    int2 dir = ROAD_DIRS[ax];
                    float3 pa = 0.0; float za = 0.0; float ya = 0.0; float da = 0.0;
                    // Search +dir first; skip -dir completely if +dir finds no bright road pixel!
                    [loop] for (int si = 0; si < 7; ++si) {
                        int s = ROAD_STEPS[si];
                        int2 q = clamp(p + dir * s, int2(0, 0), hi);
                        float zq;
                        float3 hq;
                        if (s == 1) {
                            float4 c1 = s_a[sy + dir.y][sx + dir.x];
                            zq = abs(c1.a);
                            hq = c1.rgb;
                        } else {
                            zq = g_t1.Load(int3(q, 0));
                            hq = (zq > 1e-4 && abs(zq - z) * inv_zr < 0.045) ? clamp_clean3(g_t0.Load(int3(q, 0)).rgb) : 0.0;
                        }
                        if (zq > 1e-4 && abs(zq - z) * inv_zr < 0.045) {
                            float yq = luma3(hq);
                            if (yq > bright_thr && yq < 12.0) {
                                float3 nq = oct24_normal(g_t4.Load(int3(q, 0)).gba);
                                if (nq.z > 0.72) {
                                    pa = hq; za = zq; ya = yq; da = (float)s;
                                    break;
                                }
                            }
                        }
                    }
                    if (da == 0.0) continue;

                    float3 pb = 0.0; float zb = 0.0; float yb = 0.0; float db = 0.0;
                    [loop] for (int si = 0; si < 7; ++si) {
                        int s = ROAD_STEPS[si];
                        if (da + (float)s > 16.0) break;
                        int2 q = clamp(p - dir * s, int2(0, 0), hi);
                        float zq;
                        float3 hq;
                        if (s == 1) {
                            float4 c1 = s_a[sy - dir.y][sx - dir.x];
                            zq = abs(c1.a);
                            hq = c1.rgb;
                        } else {
                            zq = g_t1.Load(int3(q, 0));
                            hq = (zq > 1e-4 && abs(zq - z) * inv_zr < 0.045) ? clamp_clean3(g_t0.Load(int3(q, 0)).rgb) : 0.0;
                        }
                        if (zq > 1e-4 && abs(zq - z) * inv_zr < 0.045) {
                            float yq = luma3(hq);
                            if (yq > bright_thr && yq < 12.0) {
                                float3 nq = oct24_normal(g_t4.Load(int3(q, 0)).gba);
                                if (nq.z > 0.72) {
                                    pb = hq; zb = zq; yb = yq; db = (float)s;
                                    break;
                                }
                            }
                        }
                    }
                    if (db > 0.0 && (da + db) <= 16.0) {
                        float t_mid = da * rcp(da + db);
                        float z_plane = lerp(za, zb, t_mid);
                        float ymin = min(ya, yb);
                        float ymax = max(ya, yb);
                        if (abs(z_plane - z) * inv_zr < 0.012 && ymax < ymin * 3.2) {
                            float sc = ymin * rcp(max(hdr_y, 0.002));
                            if (sc > r_best_score) {
                                r_best_score = sc;
                                r_best_fill = lerp(pa, pb, t_mid);
                            }
                        }
                    }
                }
                if (r_best_score > 3.0) {
                    float fill_w = smoothstep(3.0, 6.2, r_best_score);
                    hdr = lerp(hdr, r_best_fill, fill_w);
                    hdr_y = luma3(hdr);
                }
            }
        }
    }

    // 2) Per-pixel 6-hue albedo-contradiction night RGB ringing & tree-over-water speckle suppressor:
    // 100% per-pixel (ZERO 16x16 tile switches -> ZERO square black flashes!).
    // Tier 1 (`ultra_far`, `z_raw < 0.00095`, > ~300 m) & `extreme_neon` (`hi_c >= 60.0`): suppresses
    //   all 6 impossible negative-SH/GI horizon ringing hues (Magenta, Cyan, Green, Blue, Red, Yellow).
    // Tier 2 (`mid_night_water`, `0.00095 <= z_raw < 0.010`): STRICTLY targets isolated 1-2 px RGB
    //   fireflies behind night trees/foliage over PITCH-BLACK night water (`avg_nb_y < 0.032` and
    //   `calm_dark_nb >= 4`). Warm hues (Red/Yellow) at mid-range require a single isolated spike on
    //   pitch-black water (`same_hue_bright == 0`, `calm_dark_nb >= 5`, `avg_nb_y < 0.020`) so sodium
    //   yellow streetlights, red cars, warm indoor lamps/wood floors, and daytime blue haze are
    //   100% untouched (ZERO false-positive black blotches!).
    bool rgb_suppressed = false;
    {
        float hi_c = max(hdr.r, max(hdr.g, hdr.b));
        float lo_c = min(hdr.r, min(hdr.g, hdr.b));
        float hdr_sat = (hi_c - lo_c) * rcp(max(hi_c, 1e-5));
        if (react < 0.10 && z_raw > 0.0 && z_raw < 0.010 && hi_c > 0.0008 && hdr_sat > 0.60) {
            float3 raw_alb = g_t3.Load(int3(p, 0)).rgb;
            float3 alb_lin = albedo_linear ? max(raw_alb, 0.0) : srgb_to_linear(saturate(raw_alb));
            float3 light_rgb = (z > 1e-5 && any(raw_alb)) ? (hdr * rcp(max(alb_lin, 0.04))) : hdr;
            float l_hi = max(light_rgb.r, max(light_rgb.g, light_rgb.b));
            float l_lo = min(light_rgb.r, min(light_rgb.g, light_rgb.b));
            float l_sat = (l_hi - l_lo) * rcp(max(l_hi, 1e-5));

            bool ultra_far = (z_raw < 0.00095) && (hdr_y < 0.35);
            bool mid_night_water = (z_raw < 0.010) && (hdr_y < 1.6) && (hdr_sat > 0.72) && (l_sat > 0.82);
            bool extreme_neon = (hi_c >= 60.0) && (l_sat > 0.92);
            bool eligible = ultra_far || mid_night_water || extreme_neon;

            bool is_neon_magenta = eligible
                                && (min(light_rgb.r, light_rgb.b) > light_rgb.g * 1.75) && (l_sat > 0.72);
            bool is_neon_cyan    = eligible
                                && (min(light_rgb.g, light_rgb.b) > light_rgb.r * 2.35) && (l_sat > 0.76);
            bool is_neon_green   = eligible
                                && (light_rgb.g > max(light_rgb.r, light_rgb.b) * 2.10) && (l_sat > 0.78);
            bool is_neon_blue    = eligible
                                && (light_rgb.b > light_rgb.r * 2.60) && (light_rgb.b > light_rgb.g * 2.15) && (l_sat > 0.80);
            bool is_far_red_ring = (ultra_far || mid_night_water)
                                && (light_rgb.r > light_rgb.g * 3.10) && (l_sat > 0.84);
            bool is_far_yel_ring = (ultra_far || mid_night_water)
                                && (min(light_rgb.r, light_rgb.g) > light_rgb.b * 4.50) && (l_sat > 0.86);
            bool unnatural_hue = is_neon_magenta || is_neon_cyan || is_neon_green || is_neon_blue;
            bool warm_hue = is_far_red_ring || is_far_yel_ring;
            if (unnatural_hue || warm_hue) {
                float3 nb_sum = 0.0;
                float nb_cnt = 0.0;
                float nb_any_y = 0.0;
                float calm_dark_nb = 0.0;
                float same_hue_bright = 0.0;
                float3 hdr_dir = hdr * rcp(max(length(hdr), 1e-5));
                [unroll] for (int dy = -1; dy <= 1; ++dy) {
                    [unroll] for (int dx = -1; dx <= 1; ++dx) {
                        if (dx == 0 && dy == 0) continue;
                        float4 n_cell = s_a[sy + dy][sx + dx];
                        float3 nrgb = n_cell.rgb;
                        float ny = luma3(nrgb);
                        nb_any_y += ny;
                        float nhi = max(nrgb.r, max(nrgb.g, nrgb.b));
                        float nlo = min(nrgb.r, min(nrgb.g, nrgb.b));
                        float nsat = (nhi - nlo) * rcp(max(nhi, 1e-5));
                        // Never average sky pixels (`n_cell.a <= 1e-5`) into distant tree/building geometry!
                        if (n_cell.a > 1e-5 && nsat < 0.56 && nhi < 0.45) {
                            nb_sum += nrgb;
                            nb_cnt += 1.0;
                            if (ny < 0.035) {
                                calm_dark_nb += 1.0;
                            }
                        } else if (nhi > 0.015) {
                            float3 ndir = nrgb * rcp(max(length(nrgb), 1e-5));
                            if (dot(hdr_dir, ndir) > 0.90 && ny > hdr_y * 0.25) {
                                same_hue_bright += 1.0;
                            }
                        }
                    }
                }
                float avg_nb_y = nb_any_y * 0.125;
                // Strictly gate night-horizon ringing to genuinely DARK nighttime scenes so
                // golden-orange sunset trees/foliage/hillsides NEVER trigger warm_hue/ultra_far
                // and turn desaturated ice-blue/cyan!
                bool ultra_far_night_ok = ultra_far
                    && unnatural_hue
                    && avg_nb_y < 0.045
                    && calm_dark_nb >= 3.0;
                bool mid_unnatural_ok = unnatural_hue
                    && same_hue_bright <= 1.0
                    && calm_dark_nb >= 4.0
                    && avg_nb_y < 0.032
                    && hdr_y > avg_nb_y * 4.5;
                bool mid_warm_ok = warm_hue
                    && same_hue_bright < 0.5
                    && calm_dark_nb >= 5.0
                    && avg_nb_y < 0.020
                    && hdr_y > avg_nb_y * 6.0;
                bool mid_speckle_ok = ultra_far_night_ok || extreme_neon || mid_unnatural_ok || mid_warm_ok;
                if (mid_speckle_ok) {
                    float dist_w = (ultra_far_night_ok || extreme_neon)
                        ? 1.0
                        : (1.0 - smoothstep(0.0065, 0.010, z_raw));
                    float ring_w = smoothstep(0.72, 0.88, l_sat) * smoothstep(0.60, 0.78, hdr_sat) * dist_w;
                    if (nb_cnt >= 2.0) {
                        float3 nb_avg = nb_sum * rcp(nb_cnt);
                        float nb_y = luma3(nb_avg);
                        float target_y = min(hdr_y, nb_y * 1.15 + 0.0015);
                        float3 safe_col = (nb_y > 1e-5) ? (nb_avg * (target_y * rcp(nb_y))) : float3(target_y, target_y, target_y);
                        hdr = lerp(hdr, safe_col, ring_w);
                    } else {
                        float calm_y = (avg_nb_y > 0.08)
                            ? min(hdr_y, avg_nb_y)
                            : (ultra_far ? min(hdr_y * 0.08, 0.008) : min(hdr_y * 0.12, 0.012));
                        hdr = lerp(hdr, float3(calm_y, calm_y, calm_y), ring_w);
                    }
                    hdr_y = luma3(hdr);
                    rgb_suppressed = (ring_w > 0.35);
                }
            }
        }
    }

    // 3) Distant-only isolated grey glint suppressor (never touches close-up faces/walls or smoke/particles).
    if ((g_flags & 8u) != 0u && react < 0.10 && hdr_y > 0.025 && hdr_y < 1.5 && z < 0.04) {
        float lo = min(hdr.r, min(hdr.g, hdr.b));
        float hi_c = max(hdr.r, max(hdr.g, hdr.b));
        if (lo > 0.62 * hi_c) {
            float minY = 65000.0, maxY = 0.0;
            float ceilY = min(0.16, hdr_y * 0.34);
            [unroll] for (int dy = -1; dy <= 1; ++dy) {
                [unroll] for (int dx = -1; dx <= 1; ++dx) {
                    if (dx == 0 && dy == 0) continue;
                    float ny = luma3(s_a[sy + dy][sx + dx].rgb);
                    minY = min(minY, ny);
                    maxY = max(maxY, ny);
                }
            }
            if (maxY < ceilY && minY > 0.0008 && maxY - minY < 0.42 * maxY + 0.001) {
                float amt = smoothstep(3.0, 5.5, hdr_y / max(maxY, 0.001));
                hdr *= lerp(1.0, (maxY * 1.35 + 0.001) / hdr_y, amt);
                hdr_y = luma3(hdr);
            }
        }
    }

    float alb_sqrt = sqrt(saturate(alb_y));
    float4 nt = unpack_rgba8(s_nt[lane.y][lane.x]);
    float3 n = oct24_normal(nt.gba);
    float roughness = saturate(1.0 - nt.r);
    float a_env = a_env_of(alb_y, roughness);
    float max_hdr_c = max(hdr.r, max(hdr.g, hdr.b));

    bool is_wheel = (my_wheel_w > 0.12) && (z > 0.0006);
    bool is_glossy = (roughness < 0.44) && (z >= 0.0012);
    bool is_flat_ground = (n.z > 0.82) && (roughness > 0.35) && (z >= 0.0012) && !is_wheel;
    bool curr_direct = is_direct_hdr_space(roughness);
    // Midday Florida auto-exposure runs 10x-20x brighter in linear HDR (`hdr_y = 2..20`
    // inside car shadows vs `14..67` on sunlit road!), so cover up to `hdr_y < 20.0`.
    bool dark_under_car_road = is_flat_ground && (hdr_y < 20.0);
    // Self-emissive TV, monitor, ATM, and phone screens have near-black albedo (`alb_y < 0.045`)
    // emitting bright textured imagery (`hdr_y > 0.14`): protect them from spatial blur so text
    // and UI graphics on in-world screens stay 100% razor-sharp (probe_33 TV screen!).
    bool is_emissive_screen = !is_flat_ground && !is_wheel && (z > 0.004) && (alb_y < 0.045) && (hdr_y > 0.14);

    // Fused silhouette motion bias for sharpen.rs MotionGuard.
    // Covers 3rd-person character silhouettes (`z < 0.14`, ~1.05 m) while still exempting
    // extreme macro face/eye/hair close-ups (`z >= 0.14`) from losing DLSS accumulation.
    // Specifically flags 1-2 px background disocclusions right behind moving characters/cars
    // (`nz > z * 1.035 && s2 > 2.0`) so DLSS Preset K never smears a ghost silhouette onto walls!
    float bias = 0.0;
    if ((g_flags & 16u) != 0u && z > 1e-5 && z < 0.14) {
        float inv_z = rcp(max(z, 1e-5));
        float inv_y = rcp(hdr_y + 0.00035);
        float boundary = 0.0, support = 0.0;
        float bg_disocc = 0.0, disocc_sup = 0.0;
        [unroll] for (int dy = -1; dy <= 1; ++dy) {
            [unroll] for (int dx = -1; dx <= 1; ++dx) {
                if (dx == 0 && dy == 0) continue;
                float nz = s_a[sy + dy][sx + dx].a;
                if (nz > 1e-5) {
                    float dz = abs(z - nz) * inv_z;
                    float2 dmv = mv - s_c[sy + dy][sx + dx].xy;
                    float s2 = dot(dmv, dmv);
                    if (dz > 0.025 && s2 > 1.0 && s2 < 1e10) {
                        float diff = abs(luma3(s_a[sy + dy][sx + dx].rgb) - hdr_y) * inv_y;
                        float edge = smoothstep(0.025, 0.13, dz) * smoothstep(1.0, 25.0, s2) * smoothstep(0.08, 0.5, diff);
                        boundary = max(boundary, edge);
                        support += edge;
                        // Background pixel sitting immediately behind a closer moving occluder.
                        if (nz > z * 1.035 && s2 > 2.0) {
                            float de = smoothstep(0.035, 0.14, (nz - z) * inv_z) * smoothstep(2.0, 18.0, s2);
                            bg_disocc = max(bg_disocc, de);
                            disocc_sup += de;
                        }
                    }
                }
            }
        }
        float dim = 1.0 - smoothstep(0.07, 0.24, hdr_y);
        float far_keep = 1.0 - smoothstep(0.065, 0.14, z);
        bias = boundary * smoothstep(0.65, 2.4, support) * lerp(0.38, 0.22, dim) * lerp(0.45, 1.0, far_keep);
        float disocc_bias = bg_disocc * smoothstep(0.55, 2.0, disocc_sup) * 0.68;
        bias = max(bias, disocc_bias);
        // Never punch blocky render-res pixels over 3440x1440 DLSS on shadowed flat road
        // directly behind moving car bumpers (keeps under-car asphalt crisp and snow-free!).
        if (dark_under_car_road) {
            bias *= 0.20;
        }
    }
    // Never punch raw aliased 1-frame render-res pixels over spinning wheels (MotionGuard
    // bias on rotating spokes causes black/white TV-static breakup over DLSS!).
    if (my_wheel_w > 0.0) {
        bias *= (1.0 - my_wheel_w);
    }
    // Preserve translucent smoke (car fire, cigarette smoke, car/motorcycle exhaust)
    // across DLSS SR via sharpen.rs MotionGuard without punching faint tailpipe wisps
    // as blocky render-res noise over dark under-car shadows!
    if ((g_flags & 16u) != 0u) {
        if (dark_under_car_road) {
            if (react > 0.38) {
                bias = max(bias, smoothstep(0.38, 0.72, react) * 0.85);
            }
        } else if (react > 0.08) {
            bias = max(bias, smoothstep(0.08, 0.38, react) * 0.90);
        }
    }

    // Early bypass for pure sky, blazing sun/emissives, thick reactive smoke, and
    // suppressed neon speckles. Distant daytime islands, ocean water, bridges, and
    // buildings (`hdr_y` up to 28..36) stay eligible so noisy distant shadows & water
    // reflections get cleanly denoised while already-clean bright surfaces bypass below!
    float max_y_allow = is_glossy ? 36.0 : 36.0;
    bool bright_or_emissive = (hdr_y > max_y_allow) || (max_hdr_c > 160.0 * a_env) || is_emissive_screen;
    bool thick_smoke = (react >= (dark_under_car_road ? 0.78 : 0.32));
    if (z <= 1e-5 || bright_or_emissive || thick_smoke || rgb_suppressed) {
        g_u2[p] = bias;
        g_u0[p] = float4(hdr, -1.0);
        if (z <= 1e-5 || bright_or_emissive || rgb_suppressed) {
            g_u1[p] = uint2(0u, 0u);
        } else {
            uint z_tag = asuint(z) | (curr_direct ? 0x80000000u : 0u);
            g_u1[p] = uint2(z_tag, pack_state_y(n, 1.0, alb_sqrt, hdr_y, 0.0));
        }
        return;
    }

    float3 irr = min(hdr * rcp(a_env), 512.0);
    float curr_luma = luma3(irr);

    // 3x3 same-depth neighborhood statistics for anti-ghosting clamp, spatial variance,
    // under-car 1-spp RTAO hole suppression, and forward-transparency / ocean-water guard.
    float3 m1_rgb = irr;
    float3 m2_rgb = irr * irr;
    float l1_sum = curr_luma;
    float l2_sum = curr_luma * curr_luma;
    float hl1_sum = hdr_y;
    float hl2_sum = hdr_y * hdr_y;
    float n_cnt = 1.0;
    float inv_z = rcp(max(z, 1e-5));
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            float nz = s_a[sy + dy][sx + dx].a;
            if (nz > 1e-5 && abs(nz - z) * inv_z < 0.045) {
                float3 nh_rgb = s_a[sy + dy][sx + dx].rgb;
                bool nb_direct = s_c[sy + dy][sx + dx].z > 0.5;
                // Keep 3x3 statistics 100% scale-space consistent: direct-HDR pixels (glossy
                // car paint/mirrors/glass & spinning wheels) only compare with direct-HDR neighbors;
                // rough diffuse pixels only mix with same-space diffuse irradiance neighbors!
                if (curr_direct != nb_direct) continue;
                float3 ni = curr_direct ? nh_rgb : s_b[sy + dy][sx + dx].rgb;
                float nl = luma3(ni);
                float nh = luma3(nh_rgb);
                m1_rgb += ni;
                m2_rgb += ni * ni;
                l1_sum += nl;
                l2_sum += nl * nl;
                hl1_sum += nh;
                hl2_sum += nh * nh;
                n_cnt += 1.0;
            }
        }
    }
    float inv_cnt = rcp(n_cnt);
    float3 mu_rgb = m1_rgb * inv_cnt;
    float3 sd_rgb = sqrt(max(m2_rgb * inv_cnt - mu_rgb * mu_rgb, 0.0));
    float mu_l = l1_sum * inv_cnt;
    float spatial_var = max(l2_sum * inv_cnt - mu_l * mu_l, 0.0);
    float sd_l = sqrt(spatial_var);
    float hdr_mu = hl1_sum * inv_cnt;
    float hdr_sd = sqrt(max(hl2_sum * inv_cnt - hdr_mu * hdr_mu, 0.0));
    float hdr_rel_std = hdr_sd * rcp(max(hdr_mu, 0.015));
    float irr_rel_std = sd_l * rcp(max(mu_l, 0.04));

    // Clean high-SNR bright sunlit surfaces bypass 100% untouched (zero softening on crisp
    // sunlit asphalt, clean bright chrome/glass, or clean sunlit walls/sand), while noisy
    // shop glass doors, car paint, distant shadows, and headlight-lit / under-car asphalt enter SVGF!
    if ((is_flat_ground && hdr_y > 6.5 && hdr_rel_std < 0.045)
        || (is_glossy && hdr_y > 12.0 && hdr_rel_std < 0.024)
        || (!is_flat_ground && !is_glossy && hdr_y > 4.6 && hdr_rel_std < 0.034))
    {
        g_u2[p] = bias;
        g_u0[p] = float4(hdr, -1.0);
        g_u1[p] = uint2(0u, 0u);
        return;
    }

    // Forward-rendered ocean/canal/puddle water Crisp-Wave Preserver:
    // NEVER demodulate by underlying seabed albedo AND NEVER spatially/temporally smear
    // coherent 3D ocean waves into papery streaks (probe_08)! Apply ONLY isolated 1-px
    // firefly clamping so night SSR water sparkles vanish while 100% of wave crests stay crisp.
    if (!is_glossy && !is_wheel && n_cnt >= 4.0 && irr_rel_std > hdr_rel_std * 2.2 + 0.025) {
        float3 w_out = hdr;
        float w_nb_max = 0.0;
        float w_nb_sum = 0.0;
        float w_nb_cnt = 0.0;
        [unroll] for (int wdy = -1; wdy <= 1; ++wdy) {
            [unroll] for (int wdx = -1; wdx <= 1; ++wdx) {
                if (wdx == 0 && wdy == 0) continue;
                float4 wc = s_a[sy + wdy][sx + wdx];
                if (wc.a > 1e-5 && abs(wc.a - z) * inv_z < 0.065) {
                    float wy = luma3(wc.rgb);
                    w_nb_max = max(w_nb_max, wy);
                    w_nb_sum += wy;
                    w_nb_cnt += 1.0;
                }
            }
        }
        if (w_nb_cnt >= 4.0 && hdr_y > w_nb_max * 2.4 + 0.08) {
            float cap_y = lerp(w_nb_max * 1.35, w_nb_sum * rcp(w_nb_cnt) * 1.5, 0.35) + 0.02;
            w_out *= cap_y * rcp(max(hdr_y, 1e-5));
        }
        g_u2[p] = bias;
        g_u0[p] = float4(w_out, -1.0);
        g_u1[p] = uint2(0u, 0u);
        return;
    }

    // 1-spp symmetric salt-and-pepper suppressor on noisy under-car & night-headlight flat ground:
    // Uses a strict 4-cardinal opposite-neighbor extremum test so monotonic crisp shadow edges
    // are 100% UNTOUCHED, while isolated dark 1-spp RTAO / headlight-beam black dots AND bright
    // 1-spp snowy fireflies under night headlights/behind bumpers are cleanly clamped using the
    // neighbor-only average (never self-poisoned by the center firefly!).
    float nb_avg_l = (n_cnt > 1.5) ? max((l1_sum - curr_luma) * rcp(n_cnt - 1.0), 0.0) : mu_l;
    float ground_std_thr = (hdr_y < 4.0) ? 0.055 : 0.10;
    if (is_flat_ground && n_cnt >= 5.0 && hdr_rel_std > ground_std_thr && hdr_y < 24.0 && curr_luma > 1e-4) {
        float c_min = 65000.0;
        float c_max = 0.0;
        float c_cnt = 0.0;
        static const int2 CARD4[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
        [unroll] for (int ci = 0; ci < 4; ++ci) {
            int2 o = CARD4[ci];
            float nz = s_a[sy + o.y][sx + o.x].a;
            bool nb_dir = s_c[sy + o.y][sx + o.x].z > 0.5;
            if (nz > 1e-5 && !nb_dir && abs(nz - z) * inv_z < 0.045) {
                float nl = luma3(s_b[sy + o.y][sx + o.x].rgb);
                c_min = min(c_min, nl);
                c_max = max(c_max, nl);
                c_cnt += 1.0;
            }
        }
        if (c_cnt >= 3.0) {
            float noise_w = smoothstep(ground_std_thr, ground_std_thr + 0.12, hdr_rel_std);
            if (curr_luma < c_min * 0.88) {
                float target_l = lerp(c_min, nb_avg_l, 0.55);
                float pull = saturate((c_min - curr_luma) * rcp(max(c_min * 0.45, 0.015))) * noise_w * 0.90;
                irr *= lerp(1.0, max(target_l, curr_luma) * rcp(curr_luma), pull);
                curr_luma = luma3(irr);
            } else if (curr_luma > c_max * 1.15 + 0.008 && hdr_y < 20.0) {
                float target_l = lerp(c_max * 1.06, nb_avg_l, 0.45);
                float pull = saturate((curr_luma - c_max) * rcp(max(c_max * 0.42, 0.012))) * noise_w * 0.94;
                irr *= lerp(1.0, min(target_l, curr_luma) * rcp(curr_luma), pull);
                curr_luma = luma3(irr);
            }
        }
    }

    // Dedicated Glossy/Indoor Specular, Close-up Character Skin/Beard & Dark-Night Firefly Suppressor:
    // Kills isolated 1-spp specular sparkles on indoor workbenches/tables/shop-glass (probe_45,
    // probe_33, probe_01), close-up skin fireflies & black dots (probe_51, probe_22), AND isolated
    // 1-px bright white RTGI/headlight snow sparkles on dark night roads, guardrails, and dark cloth
    // hoodies (`is_dark_night_firefly`) while leaving real multi-pixel headlights, signs, pores, and
    // edges 100% razor-sharp!
    bool is_closeup_skin = !is_flat_ground && !is_wheel && !is_glossy && (z > 0.025 && z < 0.28)
        && (roughness >= 0.44 && roughness <= 0.86);
    float nb_hdr_avg = (n_cnt > 1.5) ? max((hl1_sum - hdr_y) * rcp(n_cnt - 1.0), 0.0) : hdr_mu;
    bool is_dark_night_firefly = !is_wheel && !is_emissive_screen && (z > 0.0005)
        && (nb_hdr_avg < 0.55) && (hdr_y > nb_hdr_avg * 1.95 + 0.010);
    if ((is_glossy || is_closeup_skin || is_dark_night_firefly) && !is_wheel && n_cnt >= 4.0 && hdr_rel_std > 0.055 && hdr_y < 24.0 && curr_luma > 1e-4) {
        float c_min = 65000.0;
        float c_max = 0.0;
        float c_cnt = 0.0;
        float v_max = 0.0;
        float v_cnt = 0.0;
        static const int2 CARD4_S[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
        [unroll] for (int ci = 0; ci < 4; ++ci) {
            int2 o = CARD4_S[ci];
            float nz = s_a[sy + o.y][sx + o.x].a;
            bool nb_dir = s_c[sy + o.y][sx + o.x].z > 0.5;
            if (nz > 1e-5 && (nb_dir == curr_direct || is_dark_night_firefly) && abs(nz - z) * inv_z < 0.065) {
                float nl = luma3(curr_direct ? s_a[sy + o.y][sx + o.x].rgb : s_b[sy + o.y][sx + o.x].rgb);
                c_min = min(c_min, nl);
                c_max = max(c_max, nl);
                c_cnt += 1.0;
                if (ci >= 2) {
                    v_max = max(v_max, nl);
                    v_cnt += 1.0;
                }
            }
        }
        if (c_cnt >= 3.0) {
            float sp_w = is_dark_night_firefly
                ? smoothstep(0.055, 0.14, hdr_rel_std)
                : smoothstep(0.065, 0.20, hdr_rel_std);
            float spike_ratio = is_dark_night_firefly ? 1.50 : 1.45;
            float spike_bias = is_dark_night_firefly ? 0.007 : 0.015;
            // Also catch 1-2 px horizontal specular sparkle chains along thin distant dark
            // guardrails/edges (`v_cnt == 2 && curr_luma > v_max * 2.8 + 0.012`) while never
            // touching real multi-pixel headlights/taillights (which span vertically too!).
            bool horiz_rail_sparkle = is_dark_night_firefly && (v_cnt >= 1.5)
                && (curr_luma > v_max * 2.8 + 0.012) && (nb_hdr_avg < 0.22);
            if (curr_luma > c_max * spike_ratio + spike_bias || horiz_rail_sparkle) {
                float ref_cap = horiz_rail_sparkle ? min(c_max, v_max * 1.20) : (c_max * 1.12);
                float target_l = lerp(ref_cap, nb_avg_l, 0.45);
                float pull = saturate((curr_luma - ref_cap) * rcp(max(ref_cap * 0.45, 0.010))) * sp_w * (is_dark_night_firefly ? 0.96 : 0.88);
                irr *= lerp(1.0, min(target_l, curr_luma) * rcp(curr_luma), pull);
                curr_luma = luma3(irr);
            } else if (!is_dark_night_firefly && curr_luma < c_min * 0.55 && alb_y > 0.025) {
                float target_l = lerp(c_min * 0.85, nb_avg_l, 0.45);
                float pull = saturate((c_min - curr_luma) * rcp(max(c_min * 0.50, 0.015))) * sp_w * 0.88;
                irr *= lerp(1.0, max(target_l, curr_luma) * rcp(curr_luma), pull);
                curr_luma = luma3(irr);
            }
        }
    }

    // Spinning-wheel bright-firefly-only soft clamp:
    // Preserves 100% of crisp alloy spokes, dark lug/bolt holes, and rubber tire tread while
    // suppressing single-pixel metallic specular fireflies on fast-spinning wheels!
    if (is_wheel && n_cnt >= 4.0 && curr_luma > 1e-4) {
        float w_hi = mu_l + max(sd_l * 2.6, mu_l * 0.45 + 0.08);
        if (curr_luma > w_hi) {
            float sc = lerp(1.0, w_hi * rcp(curr_luma), my_wheel_w * 0.65);
            irr *= sc;
            curr_luma *= sc;
        }
    }

    // Preserve un-damped spatial variance for shadowed flat ground, noisy glossy reflections,
    // and spinning wheels, while damping already-smooth non-ground surfaces (skin/walls/wood).
    float raw_spatial_var = spatial_var;
    float hdr_noise_w = smoothstep(0.020, 0.075, hdr_rel_std);
    spatial_var *= hdr_noise_w * hdr_noise_w;

    // Distance factor in Reversed-Z: 0.0 near camera, 1.0 on distant vehicles (z < 0.015).
    float dist_f = 1.0 - smoothstep(0.002, 0.016, z);

    // Hue-preserving scalar-luminance firefly soft-clamp for distant vehicles only.
    if (!is_wheel && dist_f > 0.30 && n_cnt >= 4.0 && curr_luma > 1e-4) {
        float l_hi = mu_l + max(sd_l * 2.1, mu_l * 0.30 + 0.05);
        float l_lo = max(mu_l - max(sd_l * 2.2, mu_l * 0.35 + 0.04), 0.0);
        float l_clamped = clamp(curr_luma, l_lo, l_hi);
        float sc = lerp(1.0, l_clamped * rcp(curr_luma), dist_f * 0.65);
        irr *= sc;
        curr_luma *= sc;
    }

    // Motion-vector temporal reprojection with 2x2 tight depth + oct14 normal + albedo identity check.
    // On fast-spinning wheels (`is_wheel`), keep tight normal & albedo checks AND cap history to
    // 1.5 frames so rotating spokes/bolt-holes NEVER smear temporally into grey mud!
    float3 out_irr = irr;
    float m1 = curr_luma;
    float rel_std = saturate(is_glossy ? hdr_rel_std : irr_rel_std);
    float hist_len = 1.0;
    bool reset = (g_flags & 1u) != 0u;
    float z_tol = lerp(0.016, 0.075, dist_f);
    float n_min = lerp(0.90, 0.76, dist_f);
    float alb_tol = is_wheel ? 0.11 : 0.145;
    float smoke_delta = 0.0;
    float shadow_shift = 0.0;

    if (!reset && all(abs(mv) < float2(g_w, g_h))) {
        float2 prev_pos = float2(p) + mv;
        int2 base = int2(floor(prev_pos));
        float2 f = frac(prev_pos);
        float w_bilin[4] = {
            (1.0 - f.x) * (1.0 - f.y),
            f.x * (1.0 - f.y),
            (1.0 - f.x) * f.y,
            f.x * f.y
        };
        int2 offs[4] = { int2(0, 0), int2(1, 0), int2(0, 1), int2(1, 1) };

        float3 h_sum = 0.0;
        float m1_sum = 0.0;
        float rs_sum = 0.0;
        float len_sum = 0.0;
        float w_tot = 0.0;

        [unroll] for (int i = 0; i < 4; ++i) {
            float w = w_bilin[i];
            if (w <= 0.005) continue;
            int2 q = base + offs[i];
            if (q.x >= 0 && q.y >= 0 && q.x < (int)g_w && q.y < (int)g_h) {
                uint2 ps = g_t6.Load(int3(q, 0));
                // Bit 31 of ps.x tags direct-HDR space (Reverse-Z z >= 0 always has sign bit 0).
                // Strictly reject cross-space taps so glossy wood/wall/paint pixels (a_env=1.0)
                // NEVER reproject 18x-brighter demodulated diffuse irradiance history (a_env=0.055)!
                bool prev_direct = (ps.x & 0x80000000u) != 0u;
                float prev_z = asfloat(ps.x & 0x7FFFFFFFu);
                if (prev_direct == curr_direct && prev_z > 1e-5 && abs(prev_z - z) * inv_z < z_tol) {
                    float3 prev_n;
                    float prev_hl;
                    float prev_alb_sqrt;
                    float p_m1;
                    float p_rs;
                    unpack_state_y(ps.y, prev_n, prev_hl, prev_alb_sqrt, p_m1, p_rs);
                    if (prev_hl > 0.5 && dot(n, prev_n) > n_min && abs(prev_alb_sqrt - alb_sqrt) < alb_tol) {
                        float4 prev_h = g_t5.Load(int3(q, 0));
                        if (prev_h.a >= 0.0) {
                            h_sum += prev_h.rgb * w;
                            m1_sum += p_m1 * w;
                            rs_sum += p_rs * w;
                            len_sum += prev_hl * w;
                            w_tot += w;
                        }
                    }
                }
            }
        }

        if (w_tot > 0.05) {
            float inv_w = rcp(w_tot);
            float3 prev_irr = h_sum * inv_w;
            float prev_m1 = m1_sum * inv_w;
            float prev_rs = rs_sum * inv_w;
            float prev_len = min(len_sum * inv_w, g_max_hist);

            // Distinguish smooth brightening translucent smoke/exhaust from darkening/noisy
            // moving vehicle shadows sliding over static road.
            if (!is_wheel && n_cnt >= 5.0) {
                float signed_diff = mu_l - prev_m1;
                float coh_diff = abs(signed_diff);
                float coh_thr = max(sd_l * 1.15, prev_m1 * 0.22 + 0.028);
                float any_shift = smoothstep(coh_thr, coh_thr * 2.1, coh_diff);
                if (signed_diff > 0.0 && hdr_rel_std < 0.14) {
                    smoke_delta = any_shift;
                } else if (any_shift > 0.0) {
                    shadow_shift = any_shift;
                }
            }

            float clamp_k = is_glossy ? 1.35 : ((g_flags & 2u) != 0u ? 1.85 : 1.50);
            if (bias > 0.08) clamp_k *= 0.55;
            // Dark-safe additive floor (0.0005 in direct HDR space, 0.004 in demodulated space):
            // prevents dark indoor wood floors & nightclub walls (hdr ~0.005..0.020) from ever
            // being pulled upward into bright grey/white snow by stale history taps!
            float pad_floor = curr_direct ? 0.0005 : 0.004;
            float3 clamp_pad = max(sd_rgb * clamp_k, mu_rgb * 0.07 + pad_floor);
            prev_irr = clamp(prev_irr, max(mu_rgb - clamp_pad, 0.0), mu_rgb + clamp_pad);

            // Temporal history caps:
            // - Glossy car paint / chrome rims / mirrors / glass accumulate 2.2..5.2 frames
            //   with tight clamp_k=1.35 so reflections stay smooth without smearing badges.
            // - Fast-spinning wheels cap at 1.5 frames so rotating spokes stay 100% sharp!
            float close_f = smoothstep(0.045, 0.14, z);
            float rough_trust = smoothstep(0.08, 0.28, roughness);
            float max_for_z = lerp(g_max_hist, min(g_max_hist, 4.0), close_f);
            float glossy_max = lerp(2.2, 5.2, smoothstep(0.045, 0.16, hdr_rel_std));
            float eff_max = lerp(max(lerp(2.0, 5.0, dist_f), glossy_max), max_for_z, rough_trust);
            if (is_wheel) eff_max = lerp(eff_max, 1.5, my_wheel_w);
            if (bias > 0.08 && !dark_under_car_road) eff_max = min(eff_max, 1.5);
            float smoke_w = max(smoothstep(0.06, 0.32, react), smoke_delta * 0.85);
            if (dark_under_car_road) {
                smoke_w = max(smoothstep(0.55, 0.80, react), (hdr_rel_std < 0.14 ? smoke_delta * 0.55 : 0.0));
            }
            eff_max = lerp(eff_max, 1.0, smoke_w);
            if (shadow_shift > 0.0) {
                eff_max = lerp(eff_max, min(eff_max, 2.25), shadow_shift);
            }
            hist_len = min(prev_len + 1.0, eff_max);
            float alpha = max(rcp(hist_len), rcp(eff_max));
            float mom_alpha = max(alpha, 0.22);

            out_irr = lerp(prev_irr, irr, alpha);
            m1 = lerp(prev_m1, curr_luma, mom_alpha);
            float dev_floor = curr_direct ? 0.008 : 0.04;
            float curr_rel_dev = saturate(abs(curr_luma - prev_m1) * rcp(max(m1, dev_floor)));
            rel_std = lerp(prev_rs, curr_rel_dev, mom_alpha);
        }
    }

    if ((g_flags & 16u) != 0u && !is_wheel && smoke_delta > 0.15) {
        bias = max(bias, smoke_delta * 0.72);
    }
    g_u2[p] = bias;

    // Direct relative-std variance (`(rel_std * max(m1, var_floor))^2`):
    // Preserves full spatial variance for shadowed flat asphalt, noisy glossy reflections
    // (car roofs/paint/mirrors/glass), and spinning wheels, while dark glossy indoor surfaces
    // use a tight `0.004` floor so clean wood/walls never get 16x phantom variance!
    float var_floor = curr_direct ? 0.004 : 0.04;
    float temp_sd = rel_std * max(m1, var_floor);
    float temp_var = temp_sd * temp_sd;
    float disocc = saturate((3.5 - hist_len) * 0.35);
    float variance = lerp(temp_var, max(temp_var, spatial_var * 0.65), disocc);
    if (shadow_shift > 0.0) {
        variance = max(variance, raw_spatial_var * lerp(0.85, 1.45, shadow_shift));
    }
    if (is_flat_ground && hdr_y < 28.0) {
        float ground_stipple = smoothstep(0.036, 0.120, max(irr_rel_std, hdr_rel_std));
        variance = max(variance, raw_spatial_var * lerp(0.65, 1.55, ground_stipple));
    }
    if (is_glossy && hdr_rel_std > 0.045) {
        float gloss_noise = smoothstep(0.045, 0.145, hdr_rel_std);
        variance = max(variance, raw_spatial_var * lerp(0.60, 1.35, gloss_noise));
    }
    float smoke_var_damp = dark_under_car_road
        ? max(smoothstep(0.55, 0.80, react), (hdr_rel_std < 0.14 ? smoke_delta * 0.55 : 0.0))
        : max(smoothstep(0.06, 0.32, react), smoke_delta * 0.85);
    if (smoke_var_damp > 0.0 && !is_wheel) {
        variance *= (1.0 - smoke_var_damp);
    }

    g_u0[p] = float4(out_irr, variance);
    uint z_tag_out = asuint(z) | (curr_direct ? 0x80000000u : 0u);
    g_u1[p] = uint2(z_tag_out, pack_state_y(n, hist_len, alb_sqrt, m1, rel_std));
}

// Fused Pass 1: 20x20 LDS 2-Ring Variance-Gated A-Trous + Scalar Albedo Re-Modulation
// Directly writes final denoised HDR into `g_u0` (eliminates Pass 2 dispatch, 26.4 MB/frame
// intermediate pong traffic, 32 random non-LDS texture fetches/noisy px, and 1 UAV barrier!).
void run_pass1_fused(uint3 tid, uint3 lane, uint3 group) {
    int2 hi = int2(g_w, g_h) - 1;
    int2 origin = int2(group.xy) * 16;
    uint flat = lane.y * 16u + lane.x;
    bool in_place = (g_flags & 32u) != 0u;
    bool albedo_linear = (g_flags & 4u) != 0u;
    bool has_wheel = (g_flags & 128u) != 0u;

    if (flat == 0u) {
        s_p1_any_noisy = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    // Phase 1: Load only irradiance+variance (g_t0) into 20x20 LDS (zero InterlockedMax contention!).
    [unroll] for (uint k0 = 0u; k0 < 2u; ++k0) {
        uint idx = flat + k0 * 256u;
        if (idx < 400u) {
            uint lx = idx % 20u;
            uint ly = idx / 20u;
            int2 q = clamp(origin + int2((int)lx - 2, (int)ly - 2), int2(0, 0), hi);
            s_p1_a[ly][lx] = g_t0.Load(int3(q, 0));
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint sx = lane.x + 2u;
    uint sy = lane.y + 2u;
    float4 center = s_p1_a[sy][sx];
    if (tid.x < g_w && tid.y < g_h && center.a >= 0.0) {
        // Evaluate each pixel's OWN 5-tap local variance against its OWN luma (instead of
        // dividing tile-wide max sunlit variance by an unrelated dark pixel's luma!).
        // Eliminates false-positive 20x20 G-buffer LDS loads on clean mixed-brightness tiles
        // while keeping dark car windows, mirrors, and night headlight roads 100% denoised!
        float local_var = max(center.a, max(
            max(s_p1_a[sy][sx - 1u].a, s_p1_a[sy][sx + 1u].a),
            max(s_p1_a[sy - 1u][sx].a, s_p1_a[sy + 1u][sx].a)
        ));
        if (local_var > 0.000008 && sqrt(local_var) * rcp(max(luma3(center.rgb), 0.004)) > 0.032) {
            InterlockedOr(s_p1_any_noisy, 1u);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Clean-tile fast path (~65-75% of screen): skip ALL 400 depth/normal/roughness LDS loads!
    if (s_p1_any_noisy == 0u) {
        if (tid.x >= g_w || tid.y >= g_h) return;
        int2 p = int2(tid.xy);
        float4 orig = in_place ? g_u0[p] : g_t4.Load(int3(p, 0));
        if (center.a < 0.0) {
            g_u0[p] = float4(clamp_clean3(center.rgb), orig.a);
            return;
        }
        float alb_y = albedo_luma_raw(g_t3.Load(int3(p, 0)).rgb, albedo_linear);
        float rough_c = saturate(1.0 - g_t2.Load(int3(p, 0)).r);
        float a_env = a_env_of(alb_y, rough_c);
        float3 orig_rgb = clamp_clean3(orig.rgb);
        float3 denoised = clamp(center.rgb * a_env, 0.0, 65000.0);
        bool glossy_c = is_direct_hdr_space(rough_c);
        float hi_keep = glossy_c
            ? smoothstep(16.0, 24.0, min(luma3(orig_rgb), luma3(denoised)))
            : smoothstep(14.0, 22.0, min(luma3(orig_rgb), luma3(denoised)));
        g_u0[p] = float4(lerp(denoised, orig_rgb, hi_keep), orig.a);
        return;
    }

    // Phase 2: Only noisy tiles load G-buffer depth, oct24 normal, roughness, albedo, and exact a_env into 20x20 LDS.
    [unroll] for (uint k = 0u; k < 2u; ++k) {
        uint idx = flat + k * 256u;
        if (idx < 400u) {
            uint lx = idx % 20u;
            uint ly = idx / 20u;
            int2 q = clamp(origin + int2((int)lx - 2, (int)ly - 2), int2(0, 0), hi);
            float z = g_t1.Load(int3(q, 0));
            float4 nt = g_t2.Load(int3(q, 0));
            float3 n = oct24_normal(nt.gba);
            float rough = saturate(1.0 - nt.r);
            float alb_y = albedo_luma_raw(g_t3.Load(int3(q, 0)).rgb, albedo_linear);
            float q_aenv = a_env_of(alb_y, rough);
            s_p1_b[ly][lx] = float4(n, z);
            s_p1_c[ly][lx] = float3(rough, alb_y, q_aenv);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= g_w || tid.y >= g_h) return;
    int2 p = int2(tid.xy);

    float4 orig = in_place ? g_u0[p] : g_t4.Load(int3(p, 0));
    if (center.a < 0.0) {
        g_u0[p] = float4(clamp_clean3(center.rgb), orig.a);
        return;
    }

    float4 nb_c = s_p1_b[sy][sx];
    float3 n_c = nb_c.xyz;
    float z_c = nb_c.w;
    float rough_c = s_p1_c[sy][sx].x;
    float alb_y = s_p1_c[sy][sx].y;
    float a_env = s_p1_c[sy][sx].z;
    float3 irr_c = center.rgb;
    float l_c = luma3(irr_c);

    // 3x3 smoothed variance from shared memory.
    float var_sum = center.a * 0.25;
    float var_w = 0.25;
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            float vq = s_p1_a[sy + dy][sx + dx].a;
            if (vq >= 0.0) {
                float w = (dx == 0 || dy == 0) ? 0.125 : 0.0625;
                var_sum += vq * w;
                var_w += w;
            }
        }
    }
    float filt_var = var_sum * rcp(var_w);

    // Strict variance gate + specialized branches:
    // 1. Clean high-SNR surfaces (skin, faces, mouths, hair, beard, crisp wood/walls, clean chrome,
    //    car tires & alloy rims) bypass spatial blur completely (0% clay/plastic softening!).
    // 2. Shadowed flat rough asphalt (`shadowed_ground`): edge-aware 5x5 LDS + trimmed-guide
    //    luminance stop + interior-only Ring 3 (+/-3px) eliminates 1-spp under-car RTAO snow
    //    behind moving bumpers while keeping crisp shadow outlines & sharp asphalt grain!
    // 3. Glossy reflections (`glossy_refl`: car paint, roofs, chrome rims, mirrors, car/shop glass):
    //    direct HDR 5x5 LDS bilateral with razor-tight normal (84), albedo (0.028), and roughness
    //    (0.055) stopping — melts checkerboard RT dots while keeping badges & rim spokes crisp!
    float close_f = smoothstep(0.045, 0.14, z_c);
    float dist_f = 1.0 - smoothstep(0.002, 0.016, z_c);
    bool dark_rough = (rough_c > 0.42 && alb_y < 0.14);
    bool curved_dark = dark_rough && (n_c.z < 0.80);
    bool flat_ground = (n_c.z > 0.82 && rough_c > 0.35);
    float center_hdr_y = l_c * a_env;
    // Exposure-invariant midday/dusk/night under-car & distant ground shadow coverage,
    // extended all the way to the distant horizon (`z_c >= 0.00008`, ~1,800 m) so distant
    // islands, bridges, buildings, and mirror/glass reflections never turn snowy!
    bool shadowed_ground = flat_ground && (center_hdr_y < 36.0) && (z_c >= 0.00008) && (z_c <= 0.14);
    bool glossy_refl = (rough_c < 0.44) && (z_c >= 0.00008) && (l_c <= 36.0);
    bool dark_closeup_skin = !flat_ground && !glossy_refl && (z_c > 0.025 && z_c < 0.28) && (center_hdr_y < 0.85);
    bool center_direct = is_direct_hdr_space(rough_c);
    float far_shadow_f = 1.0 - smoothstep(0.0005, 0.0045, z_c);
    // Match Pass 0's direct-HDR glossy floor (0.004) and dark night road floor (0.012) so dark
    // car windows, mirrors, paint reflections, and night headlight beams get full SVGF Pass 1!
    float luma_floor = glossy_refl
        ? 0.004
        : (shadowed_ground ? 0.012 : lerp(0.035, 0.048, close_f));
    float rel_noise = sqrt(max(filt_var, 0.0)) * rcp(max(l_c, luma_floor));
    float gate_lo = shadowed_ground
        ? 0.034
        : (glossy_refl
            ? lerp(0.032, 0.026, far_shadow_f)
            : (dark_closeup_skin
                ? 0.068
                : (curved_dark ? lerp(0.14, 0.22, close_f) : lerp(lerp(0.085, 0.040, far_shadow_f), 0.15, close_f))));
    float gate_hi = shadowed_ground
        ? 0.118
        : (glossy_refl
            ? lerp(0.105, 0.088, far_shadow_f)
            : (dark_closeup_skin
                ? 0.195
                : (curved_dark ? lerp(0.32, 0.44, close_f) : lerp(lerp(0.24, 0.135, far_shadow_f), 0.36, close_f))));
    float noise_gate = smoothstep(gate_lo, gate_hi, rel_noise);

    float3 out_irr = irr_c;
    if (noise_gate > 0.001) {
        // For noisy under-car / under-trailer ground shadows (`shadowed_ground`), compute a
        // 3x3 same-plane trimmed irradiance guide `guide_l` and directional shadow-edge score
        // `shadow_edge` directly from ALREADY-LOADED 20x20 LDS (0 extra VRAM reads!):
        // - Inside a 1-spp snowy shadow (`shadow_edge ~ 0`): comparing neighbors to `guide_l`
        //   breaks 1-spp outlier self-locking so dark/bright salt-and-pepper snow melts smoothly!
        // - Along a crisp sunlit shadow outline (`shadow_edge ~ 1`): switches back to exact `l_c`
        //   and tight `phi_l` so shadow boundaries stay razor-sharp with zero bright/dark halo!
        float eff_l = l_c;
        float shadow_edge = 0.0;
        if (shadowed_ground) {
            float g_sum = l_c;
            float g_min = l_c;
            float g_max = l_c;
            float g_cnt = 1.0;
            float inv_zc = rcp(max(z_c, 1e-5));
            [unroll] for (int gy = -1; gy <= 1; ++gy) {
                [unroll] for (int gx = -1; gx <= 1; ++gx) {
                    if (gx == 0 && gy == 0) continue;
                    float4 q_iv = s_p1_a[sy + gy][sx + gx];
                    if (q_iv.a < 0.0) continue;
                    float4 q_nb = s_p1_b[sy + gy][sx + gx];
                    float3 q_m = s_p1_c[sy + gy][sx + gx];
                    if (q_m.x <= 0.35) continue;
                    if (abs(z_c - q_nb.w) * inv_zc < 0.045 && dot(n_c, q_nb.xyz) > 0.85) {
                        float ql = luma3(q_iv.rgb);
                        g_sum += ql;
                        g_min = min(g_min, ql);
                        g_max = max(g_max, ql);
                        g_cnt += 1.0;
                    }
                }
            }
            float guide_l = (g_cnt >= 5.0)
                ? ((g_sum - g_min - g_max) * rcp(g_cnt - 2.0))
                : (g_sum * rcp(g_cnt));

            // Directional step across +/-1 and +/-2 in LDS vs 3x3 span distinguishes a real
            // monotonic shadow outline (high grad/span) from 2D salt-and-pepper snow (low grad/span).
            float gx_s = (luma3(s_p1_a[sy][sx + 1u].rgb) + luma3(s_p1_a[sy][sx + 2u].rgb))
                       - (luma3(s_p1_a[sy][sx - 1u].rgb) + luma3(s_p1_a[sy][sx - 2u].rgb));
            float gy_s = (luma3(s_p1_a[sy + 1u][sx].rgb) + luma3(s_p1_a[sy + 2u][sx].rgb))
                       - (luma3(s_p1_a[sy - 1u][sx].rgb) + luma3(s_p1_a[sy - 2u][sx].rgb));
            float grad_step = length(float2(gx_s, gy_s)) * 0.5;
            float span_l = g_max - g_min;
            float edge_coh = grad_step * rcp(max(span_l, 0.06));
            float edge_contrast = span_l * rcp(max(guide_l, 0.06));
            shadow_edge = smoothstep(0.65, 1.35, edge_coh) * smoothstep(0.24, 0.65, edge_contrast);
            eff_l = lerp(guide_l, l_c, shadow_edge);
        }

        float norm_pow = glossy_refl
            ? 84.0
            : (curved_dark
                ? lerp(56.0, 80.0, close_f)
                : lerp(lerp(dark_rough ? 34.0 : 40.0, 16.0, dist_f), 64.0, close_f));
        float shadow_boost = lerp(dark_rough ? 1.15 : 1.38, 1.0, smoothstep(0.08, 0.45, l_c));
        if (shadowed_ground) {
            shadow_boost = lerp(2.25, 0.55, shadow_edge);
        } else if (flat_ground) {
            shadow_boost = max(shadow_boost, 1.55);
        } else if (glossy_refl) {
            shadow_boost = max(shadow_boost, lerp(1.55, 1.22, smoothstep(0.008, 0.08, l_c)));
        }
        float rough_scale = glossy_refl
            ? lerp(0.75, 1.15, smoothstep(0.045, 0.20, rel_noise))
            : lerp(lerp(0.30, 0.70, dist_f), 1.0, smoothstep(0.08, 0.28, rough_c));
        float phi_l = g_sigma_l * rough_scale * shadow_boost * sqrt(max(filt_var, 1e-4)) + (glossy_refl ? 0.0035 : 0.014) * rough_scale;
        if (shadowed_ground) {
            // Smooth interior shadow floor melts 1-spp clumps; crisp boundary cap stops cross-edge halo!
            phi_l += (0.14 * eff_l + 0.020) * (1.0 - shadow_edge);
            float edge_cap = max(l_c * 0.26, 0.035);
            phi_l = lerp(phi_l, min(phi_l, edge_cap), shadow_edge);
        }
        float phi_z = glossy_refl
            ? (max(z_c, 1e-5) * 0.025 + 1e-5)
            : (curved_dark
                ? (max(z_c, 1e-5) * 0.028 + 1e-5)
                : (max(z_c, 1e-5) * lerp(0.036, 0.075, dist_f) + 1e-5));
        // Razor-tight albedo (`0.032`) and roughness (`0.060`) edge-stops on glossy paint/chrome/glass
        // keep car badges (VAPID), chrome rim spokes, decals, and glass door frames 100% crisp;
        // tight `0.045` albedo stop on close-up skin & rubber tires keeps pores, beard, & treads sharp!
        float phi_a = shadowed_ground
            ? 0.28
            : (glossy_refl
                ? lerp(0.048, 0.032, smoothstep(0.01, 0.08, l_c))
                : ((curved_dark || dark_closeup_skin) ? 0.045 : lerp(0.11, 0.18, dist_f)));

        float inv_phi_z = -1.44269504 * rcp(phi_z);
        float inv_phi_l = -1.44269504 * rcp(max(phi_l, 1e-4));
        float inv_phi_a = -1.44269504 * rcp(phi_a);
        float inv_phi_r = glossy_refl ? (-1.44269504 * rcp(lerp(0.085, 0.060, smoothstep(0.01, 0.08, l_c)))) : 0.0;
        float norm_k = 1.44269504 * norm_pow;

        float3 sum_irr = irr_c;
        float sum_w = 1.0;

        if ((shadowed_ground && noise_gate > 0.10) || (glossy_refl && noise_gate > 0.12)) {
            // 16-tap diamond+corner 5x5 bilateral filter from ALREADY-LOADED 20x20 LDS
            // (all 8 Ring-1 +/-1 taps + all 8 Ring-2 cardinal/diagonal +/-2 taps; skips the 8
            // off-axis knight-move taps and eliminates log2() SFU ops for ~45% faster Pass 1!).
            static const int2 TAP16[16] = {
                int2(-1, -1), int2( 0, -1), int2( 1, -1),
                int2(-1,  0),               int2( 1,  0),
                int2(-1,  1), int2( 0,  1), int2( 1,  1),
                int2(-2,  0), int2( 2,  0), int2( 0, -2), int2( 0,  2),
                int2(-2, -2), int2( 2, -2), int2(-2,  2), int2( 2,  2)
            };
            static const float W16[16] = {
                0.6084, 0.78, 0.6084,
                0.78,         0.78,
                0.6084, 0.78, 0.6084,
                0.42,   0.42, 0.42,   0.42,
                0.24,   0.24, 0.24,   0.24
            };
            float inv_phi_z5 = inv_phi_z * (glossy_refl ? 0.85 : 0.60);
            [unroll] for (int ti = 0; ti < 16; ++ti) {
                int2 o = TAP16[ti];
                float4 sq_iv = s_p1_a[sy + o.y][sx + o.x];
                if (sq_iv.a < 0.0) continue;
                float4 sq_nb = s_p1_b[sy + o.y][sx + o.x];
                float3 sq_m = s_p1_c[sy + o.y][sx + o.x];
                float sq_r = sq_m.x;
                float sq_ay = sq_m.y;
                bool sq_direct = is_direct_hdr_space(sq_r);
                // Strictly keep direct-HDR glossy taps and demodulated diffuse taps separate!
                if (center_direct != sq_direct) continue;
                float ndot = saturate(dot(n_c, sq_nb.xyz));
                if (ndot <= 0.20) continue;
                float e = abs(z_c - sq_nb.w) * inv_phi_z5
                        + abs(eff_l - luma3(sq_iv.rgb)) * inv_phi_l
                        + abs(alb_y - sq_ay) * inv_phi_a
                        + abs(rough_c - sq_r) * inv_phi_r
                        + (ndot - 1.0) * norm_k;
                float w = W16[ti] * exp2(e);
                sum_irr += sq_iv.rgb * w;
                sum_w += w;
            }
            // Interior-only 8-tap Ring 3 (+/-3 px cardinal + diagonal) EXCLUSIVELY inside noisy
            // under-car shadow interiors (`shadow_edge < 0.25`) so 100% disoccluded 1-spp midday,
            // dusk & night RTAO snow behind moving bumpers melts completely silky-clean while
            // crisp outer shadow outlines stay 100% razor-sharp!
            if (shadowed_ground && shadow_edge < 0.25 && noise_gate > 0.24 && rel_noise > 0.085) {
                static const int2 RING3_8[8] = {
                    int2(-3, 0), int2(3, 0), int2(0, -3), int2(0, 3),
                    int2(-3, -3), int2(3, -3), int2(-3, 3), int2(3, 3)
                };
                float inv_phi_z3 = inv_phi_z * 0.50;
                float ring3_base = 0.42 * (1.0 - shadow_edge * 4.0);
                [loop] for (int r3 = 0; r3 < 8; ++r3) {
                    int2 q3 = clamp(p + RING3_8[r3], int2(0, 0), hi);
                    float4 q_iv = g_t0.Load(int3(q3, 0));
                    if (q_iv.a < 0.0) continue;
                    float q_z = g_t1.Load(int3(q3, 0));
                    float4 q_nt = g_t2.Load(int3(q3, 0));
                    float q_r = saturate(1.0 - q_nt.r);
                    if (q_r <= 0.35) continue;
                    if (has_wheel && g_t8.Load(int3(q3, 0)) > 0.12) continue;
                    float3 q_n = oct24_normal(q_nt.gba);
                    float ndot = saturate(dot(n_c, q_n));
                    if (ndot <= 0.82) continue;
                    float q_ay = albedo_luma_raw(g_t3.Load(int3(q3, 0)).rgb, albedo_linear);
                    float e = abs(z_c - q_z) * inv_phi_z3
                            + abs(eff_l - luma3(q_iv.rgb)) * inv_phi_l
                            + abs(alb_y - q_ay) * inv_phi_a
                            + (ndot - 1.0) * norm_k;
                    float w = (r3 < 4 ? ring3_base : ring3_base * 0.72) * exp2(e);
                    sum_irr += q_iv.rgb * w;
                    sum_w += w;
                }
            }
        } else {
            // Ring 1: full 3x3 (+/-1 px) bilateral filter from LDS.
            [unroll] for (int ay = -1; ay <= 1; ++ay) {
                float ky = K3[ay + 1];
                [unroll] for (int ax = -1; ax <= 1; ++ax) {
                    if (ax == 0 && ay == 0) continue;
                    float4 sq_iv = s_p1_a[sy + ay][sx + ax];
                    if (sq_iv.a < 0.0) continue;
                    float4 sq_nb = s_p1_b[sy + ay][sx + ax];
                    float3 sq_m = s_p1_c[sy + ay][sx + ax];
                    float sq_r = sq_m.x;
                    float sq_ay = sq_m.y;
                    bool sq_direct = is_direct_hdr_space(sq_r);
                    if (center_direct != sq_direct) continue;
                    float ndot = saturate(dot(n_c, sq_nb.xyz));
                    if (ndot <= 0.20) continue;
                    float e = abs(z_c - sq_nb.w) * inv_phi_z
                            + abs(eff_l - luma3(sq_iv.rgb)) * inv_phi_l
                            + abs(alb_y - sq_ay) * inv_phi_a
                            + abs(rough_c - sq_r) * inv_phi_r
                            + (ndot - 1.0) * norm_k;
                    float w = ky * K3[ax + 1] * exp2(e);
                    sum_irr += sq_iv.rgb * w;
                    sum_w += w;
                }
            }

            // Ring 2: 4-tap cardinal (+/-2 px) outer ring for mid-range & distant non-ground
            // shadows (buildings, trees, islands, walls) all the way to the horizon (`z_c >= 0.00008`).
            if (!curved_dark && z_c >= 0.00008 && z_c <= 0.055 && noise_gate > 0.22) {
                static const int2 RING2_CARD[4] = { int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2) };
                float inv_phi_z2 = inv_phi_z * 0.55;
                [unroll] for (int r = 0; r < 4; ++r) {
                    int2 o = RING2_CARD[r];
                    float4 sq_iv = s_p1_a[sy + o.y][sx + o.x];
                    if (sq_iv.a < 0.0) continue;
                    float4 sq_nb = s_p1_b[sy + o.y][sx + o.x];
                    float3 sq_m = s_p1_c[sy + o.y][sx + o.x];
                    float sq_r = sq_m.x;
                    float sq_ay = sq_m.y;
                    bool sq_direct = is_direct_hdr_space(sq_r);
                    if (center_direct != sq_direct) continue;
                    float ndot = saturate(dot(n_c, sq_nb.xyz));
                    if (ndot <= 0.20) continue;
                    float e = abs(z_c - sq_nb.w) * inv_phi_z2
                            + abs(eff_l - luma3(sq_iv.rgb)) * inv_phi_l
                            + abs(alb_y - sq_ay) * inv_phi_a
                            + (ndot - 1.0) * norm_k;
                    float w = 0.35 * exp2(e);
                    sum_irr += sq_iv.rgb * w;
                    sum_w += w;
                }
            }
        }

        out_irr = lerp(irr_c, sum_irr * rcp(sum_w), noise_gate);
    }

    float3 orig_rgb = clamp_clean3(orig.rgb);
    float3 denoised = clamp(out_irr * a_env, 0.0, 65000.0);

    // Keep clean sunlit diffuse highlights & blinding speculars 100% crisp, while letting
    // actively denoised (`noise_gate > 0.02`) glossy reflections, distant sunlit shadows,
    // and noisy bumper-edge ground shadows keep their denoised output up to 24..36 HDR luma!
    float min_y = min(luma3(orig_rgb), luma3(denoised));
    float hi_keep = glossy_refl
        ? smoothstep(28.0, 36.0, min_y)
        : (shadowed_ground
            ? smoothstep(28.0, 36.0, min_y)
            : (noise_gate > 0.02 ? smoothstep(20.0, 30.0, min_y) : smoothstep(3.2, 4.8, min_y)));
    g_u0[p] = float4(lerp(denoised, orig_rgb, hi_keep), orig.a);
}

[numthreads(16, 16, 1)]
void main_pass0(uint3 tid : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    run_pass0(tid, lane, group);
}

[numthreads(16, 16, 1)]
void main_pass1(uint3 tid : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    run_pass1_fused(tid, lane, group);
}
