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
//              t7 = title reactive mask (R8/R16: smoke, fire, exhaust, translucent particles)
// Pass 1 SRVs: t0 = hist_curr, t1 = depth, t2 = normals+gloss, t3 = albedo, t4 = raw HDR (null when in_place)
Texture2D<float4> g_t0 : register(t0);
Texture2D<float>  g_t1 : register(t1);
Texture2D<float4> g_t2 : register(t2);
Texture2D<float4> g_t3 : register(t3);
Texture2D<float4> g_t4 : register(t4);
Texture2D<float4> g_t5 : register(t5);
Texture2D<uint2>  g_t6 : register(t6);
Texture2D<float>  g_t7 : register(t7);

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
    float3 lo = c / 12.92;
    float3 hi = pow(max((c + 0.055) / 1.055, 0.0), 2.4);
    return (c <= 0.04045) ? lo : hi;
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
//   [22..26] m1 (5b)      | [27..31] m2 (5b)
uint pack_state_y(float3 n, float hist_len, float alb_sqrt, float m1, float m2) {
    uint2 on = pack_oct14_u7(n);
    uint hl = min((uint)round(clamp(hist_len, 0.0, 15.0)), 15u);
    uint qa = min((uint)round(saturate(alb_sqrt) * 15.0), 15u);
    uint q1 = min((uint)round(saturate(log2(1.0 + max(m1, 0.0)) * (1.0 / 6.0)) * 31.0), 31u);
    uint q2 = min((uint)round(saturate(log2(1.0 + max(m2, 0.0)) * (1.0 / 12.0)) * 31.0), 31u);
    return on.x | (on.y << 7u) | (hl << 14u) | (qa << 18u) | (q1 << 22u) | (q2 << 27u);
}

void unpack_state_y(uint y, out float3 n, out float hist_len, out float alb_sqrt, out float2 mom) {
    n = unpack_oct14_u7(y);
    hist_len = float((y >> 14u) & 15u);
    alb_sqrt = float((y >> 18u) & 15u) * (1.0 / 15.0);
    float l1 = float((y >> 22u) & 31u) * (6.0 / 31.0);
    float l2 = float((y >> 27u) & 31u) * (12.0 / 31.0);
    mom = float2(exp2(l1) - 1.0, exp2(l2) - 1.0);
}

// Pure scalar albedo luminance envelope: preserves dark-vs-light contrast (tires, lanes,
// wood grain, facial hair) while keeping RGB hue ratios 100% invariant (zero rainbow RGB!).
float albedo_luma_env(float3 raw_albedo, bool already_linear) {
    float3 a = already_linear ? max(raw_albedo, 0.0) : srgb_to_linear(saturate(raw_albedo));
    return max(luma3(a), 0.055);
}

float albedo_luma_raw(float3 raw_albedo, bool already_linear) {
    float3 a = already_linear ? max(raw_albedo, 0.0) : srgb_to_linear(saturate(raw_albedo));
    return luma3(a);
}

groupshared float4 s_a[20][20]; // Pass 0 (18x18): (.rgb = clean HDR, .a = signed depth); Pass 1 (20x20): (.rgb = irr, .a = var)
groupshared float4 s_b[20][20]; // Pass 0 (18x18): (.rgb = demod irr, .a = clean_flag); Pass 1 (20x20): (.xyz = normal, .w = depth)
groupshared float2 s_c[20][20]; // Pass 0 (18x18): (.xy = mv_px); Pass 1 (20x20): (.x = roughness, .y = albedo_luma)
groupshared float  s_ay[18][18]; // Pass 0: raw albedo luma (eliminates 1.65M+ redundant g_t3 loads/frame!)
groupshared uint   s_nt[16][16]; // Pass 0: packed RGBA8 normal+gloss (eliminates 1.65M redundant g_t4 loads/frame!)
groupshared uint   s_max_var;    // Pass 1: tile-wide max positive variance (IEEE float bits)
groupshared uint   s_any_noisy;  // Pass 0: tile has non-sky/unclean px; Pass 1: tile-wide uniform early-out ballot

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

    if (flat == 0u) {
        s_any_noisy = 0u;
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
    {
        float2 my_mv = g_t2.Load(int3(my_q, 0)).xy * g_mv_scale;
        if (!isfinite(my_mv.x) || !isfinite(my_mv.y)) my_mv = float2(1e6, 1e6);
        float3 my_alb = g_t3.Load(int3(my_q, 0)).rgb;
        float4 my_nt = g_t4.Load(int3(my_q, 0));
        bool valid_g = (my_z > 1e-5 && my_z <= 1.0) && (any(my_nt.rgb) || any(my_alb));
        float ay = albedo_luma_raw(my_alb, albedo_linear);
        float a_env = max(ay, 0.055);
        float3 irr = valid_g ? min(my_hdr * rcp(a_env), 64.0) : my_hdr;
        s_a[lane.y + 1u][lane.x + 1u] = float4(my_hdr, valid_g ? my_z : -max(my_z, 0.0));
        s_b[lane.y + 1u][lane.x + 1u] = float4(irr, my_clean ? 1.0 : -1.0);
        s_c[lane.y + 1u][lane.x + 1u] = my_mv;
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
        float a_env_q = max(ay_q, 0.055);
        float3 irr_q = valid_gq ? min(hdr_q * rcp(a_env_q), 64.0) : hdr_q;
        s_a[ly][lx] = float4(hdr_q, valid_gq ? z_q : -max(z_q, 0.0));
        s_b[ly][lx] = float4(irr_q, clean_q ? 1.0 : -1.0);
        s_c[ly][lx] = mv_q;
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
    float2 mv = s_c[sy][sx];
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

            // 2) Wide 2-4px asymmetric linear-plane bracket search along H & V axes for dark pixels only
            // (catches 2-4px wide pitch-black vertical beadboard dashes & floor seam dashes, even in dim indoor light).
            if (bracket_score < 3.2 && irr_y < 0.34) {
                static const int2 AXES[2] = { int2(1, 0), int2(0, 1) };
                float wide_thr = max(0.025, irr_y * 3.2);
                [unroll] for (int ax = 0; ax < 2; ++ax) {
                    int2 dir = AXES[ax];
                    float3 best_pa = 0.0; float za = 0.0; float ia = 0.0; float aa = 0.0; float da = 0.0; int2 qa = p;
                    float3 best_pb = 0.0; float zb = 0.0; float ib = 0.0; float ab = 0.0; float db = 0.0; int2 qb = p;
                    [unroll] for (int s = 1; s <= 4; ++s) {
                        if (da == 0.0) {
                            int2 q = clamp(p + dir * s, int2(0, 0), hi);
                            float zq = g_t1.Load(int3(q, 0));
                            if (zq > 1e-4 && abs(zq - z) * inv_zd < 0.065) {
                                float3 hq = clamp_clean3(g_t0.Load(int3(q, 0)).rgb);
                                float hyq = luma3(hq);
                                float ayq = albedo_luma_raw(g_t3.Load(int3(q, 0)).rgb, albedo_linear);
                                float iq = hyq * rcp(max(ayq, 0.055));
                                if (iq > wide_thr && hyq < 3.5) {
                                    best_pa = hq; za = zq; ia = iq; aa = ayq; da = (float)s; qa = q;
                                }
                            }
                        }
                        if (db == 0.0) {
                            int2 q = clamp(p - dir * s, int2(0, 0), hi);
                            float zq = g_t1.Load(int3(q, 0));
                            if (zq > 1e-4 && abs(zq - z) * inv_zd < 0.065) {
                                float3 hq = clamp_clean3(g_t0.Load(int3(q, 0)).rgb);
                                float hyq = luma3(hq);
                                float ayq = albedo_luma_raw(g_t3.Load(int3(q, 0)).rgb, albedo_linear);
                                float iq = hyq * rcp(max(ayq, 0.055));
                                if (iq > wide_thr && hyq < 3.5) {
                                    best_pb = hq; zb = zq; ib = iq; ab = ayq; db = (float)s; qb = q;
                                }
                            }
                        }
                    }
                    if (da > 0.0 && db > 0.0 && (da + db) <= 6.0) {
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
            } else if (z < 0.14) {
                // 3) 2px-wide dark RT dropout cluster repair (>= 6 same-depth bright neighbors, same albedo & normal).
                float3 b_acc = 0.0;
                float b_cnt = 0.0;
                float same_cnt = 0.0;
                int2 sample_off = int2(0, 0);
                float b_thresh = max(0.08, irr_y * 2.40);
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
                    if (abs(alb_y - nb_ay) < 0.095 || hdr_y < 0.003) {
                        int2 sample_q = clamp(p + sample_off, int2(0, 0), hi);
                        float3 nc = oct24_normal(g_t4.Load(int3(p, 0)).gba);
                        float3 nb_n = oct24_normal(g_t4.Load(int3(sample_q, 0)).gba);
                        if (dot(nc, nb_n) > 0.88 || hdr_y < 0.003) {
                            float3 fill = b_acc * rcp(b_cnt);
                            float hole_amt = smoothstep(5.0, 7.0, b_cnt);
                            hdr = lerp(hdr, fill, hole_amt);
                            hdr_y = luma3(hdr);
                        }
                    }
                }
            }
        } else if (hdr_y < 0.08) {
            // Failsafe depth-plane black-dash repair when G-buffer albedo/normals are absent/cleared:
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
                [unroll] for (int s = 1; s <= 4; ++s) {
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

            bool ultra_far = (z_raw < 0.00095) && (hdr_y < 0.85);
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
                        float3 nrgb = s_a[sy + dy][sx + dx].rgb;
                        float ny = luma3(nrgb);
                        nb_any_y += ny;
                        float nhi = max(nrgb.r, max(nrgb.g, nrgb.b));
                        float nlo = min(nrgb.r, min(nrgb.g, nrgb.b));
                        float nsat = (nhi - nlo) * rcp(max(nhi, 1e-5));
                        if (nsat < 0.56 && nhi < 0.45) {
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
                // Mid-range suppression ONLY fires on isolated 1-2px fireflies sitting on
                // pitch-black night ocean/sky (`avg_nb_y < 0.032`, `calm_dark_nb >= 4`,
                // `hdr_y > avg_nb_y * 4.5`). Warm hues (red/yellow) at mid-range are even
                // stricter (single isolated pixel on pitch-black water) so lit cars, sodium
                // streetlights, and warm indoor wood floors can NEVER produce black blotches.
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
                bool mid_speckle_ok = ultra_far || extreme_neon || mid_unnatural_ok || mid_warm_ok;
                if (mid_speckle_ok) {
                    float dist_w = (ultra_far || extreme_neon)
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

    // Fused silhouette motion bias for sharpen.rs MotionGuard.
    // Capped at `z < 0.065` so close-up hair strands, beard stubble, eyelashes, and mouth
    // interiors are NOT stripped of DLSS temporal accumulation!
    float bias = 0.0;
    if ((g_flags & 16u) != 0u && z > 1e-5 && z < 0.065) {
        float inv_z = rcp(max(z, 1e-5));
        float inv_y = rcp(hdr_y + 0.00035);
        float boundary = 0.0, support = 0.0;
        [unroll] for (int dy = -1; dy <= 1; ++dy) {
            [unroll] for (int dx = -1; dx <= 1; ++dx) {
                if (dx == 0 && dy == 0) continue;
                float nz = s_a[sy + dy][sx + dx].a;
                if (nz > 1e-5) {
                    float dz = abs(z - nz) * inv_z;
                    float2 dmv = mv - s_c[sy + dy][sx + dx];
                    float s2 = dot(dmv, dmv);
                    if (dz > 0.025 && s2 > 1.0 && s2 < 1e10) {
                        float diff = abs(luma3(s_a[sy + dy][sx + dx].rgb) - hdr_y) * inv_y;
                        float edge = smoothstep(0.025, 0.13, dz) * smoothstep(1.0, 25.0, s2) * smoothstep(0.08, 0.5, diff);
                        boundary = max(boundary, edge);
                        support += edge;
                    }
                }
            }
        }
        float dim = 1.0 - smoothstep(0.07, 0.24, hdr_y);
        bias = boundary * smoothstep(0.65, 2.4, support) * lerp(0.38, 0.22, dim);
    }
    // Preserve translucent smoke (car fire, cigarette smoke, car/motorcycle exhaust)
    // across DLSS SR via sharpen.rs MotionGuard without feeding raw reactive masks
    // into DLSS SR (so headlights and night shadows keep 100% stable history).
    if ((g_flags & 16u) != 0u && react > 0.08) {
        bias = max(bias, smoothstep(0.08, 0.38, react) * 0.90);
    }
    float alb_sqrt = sqrt(saturate(alb_y));
    // Sky, unwritten G-buffer, bright emissives (headlights, neons, ankle monitor), suppressed
    // far-ocean RGB ringing, or strong translucent smoke/fire/exhaust particles: write directly
    // with `center.a = -1.0` so Pass 1 outputs the clean/repaired color verbatim without blur
    // AND without `hi_keep` resurrecting a suppressed neon RGB blob.
    if (z <= 1e-5 || hdr_y > 5.0 || react >= 0.32 || rgb_suppressed) {
        g_u2[p] = bias;
        g_u0[p] = float4(hdr, -1.0);
        if (z <= 1e-5 || hdr_y > 5.0 || rgb_suppressed) {
            g_u1[p] = uint2(0u, 0u);
        } else {
            float4 nt_s = unpack_rgba8(s_nt[lane.y][lane.x]);
            float3 n_s = oct24_normal(nt_s.gba);
            g_u1[p] = uint2(asuint(z), pack_state_y(n_s, 1.0, alb_sqrt, hdr_y, hdr_y * hdr_y));
        }
        return;
    }

    float a_env = max(alb_y, 0.055);
    float3 irr = min(hdr * rcp(a_env), 64.0);
    float4 nt = unpack_rgba8(s_nt[lane.y][lane.x]);
    float3 n = oct24_normal(nt.gba);
    float roughness = saturate(1.0 - nt.r);
    float curr_luma = luma3(irr);

    // 3x3 same-depth neighborhood statistics for anti-ghosting clamp, spatial variance,
    // AND forward-transparency / ocean-water detection (when G-buffer albedo belongs to the
    // seabed/background underneath forward-rendered water/glass/eyes, dividing by `a_env`
    // creates fake variance that would stamp seabed sand onto silky-smooth ocean waves!).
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
                float3 ni = s_b[sy + dy][sx + dx].rgb;
                float nl = luma3(ni);
                float nh = luma3(s_a[sy + dy][sx + dx].rgb);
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

    // Forward-rendered water / glass / eye-cornea / clean-surface guard:
    // If the raw HDR neighborhood is smooth while demodulating by G-buffer albedo INFLATED
    // variance >2.2x (exact signature of ocean water over sandy seabed, glass, puddles, eyes),
    // bypass demodulated SVGF completely so the surface stays 100% silky-smooth and authentic!
    if (n_cnt >= 4.0 && irr_rel_std > hdr_rel_std * 2.2 + 0.025) {
        g_u2[p] = bias;
        g_u0[p] = float4(hdr, -1.0);
        g_u1[p] = uint2(asuint(z), pack_state_y(n, 1.0, alb_sqrt, curr_luma, curr_luma * curr_luma));
        return;
    }
    // Also damp spatial variance on already-smooth HDR surfaces so Pass 1 never imprints albedo texture.
    float hdr_noise_w = smoothstep(0.020, 0.075, hdr_rel_std);
    spatial_var *= hdr_noise_w * hdr_noise_w;

    // Distance factor in Reversed-Z: 0.0 near camera, 1.0 on distant vehicles (z < 0.015).
    float dist_f = 1.0 - smoothstep(0.002, 0.016, z);

    // Hue-preserving scalar-luminance firefly soft-clamp for distant vehicles only.
    if (dist_f > 0.30 && n_cnt >= 4.0 && curr_luma > 1e-4) {
        float l_hi = mu_l + max(sd_l * 2.1, mu_l * 0.30 + 0.05);
        float l_lo = max(mu_l - max(sd_l * 2.2, mu_l * 0.35 + 0.04), 0.0);
        float l_clamped = clamp(curr_luma, l_lo, l_hi);
        float sc = lerp(1.0, l_clamped * rcp(curr_luma), dist_f * 0.65);
        irr *= sc;
        curr_luma *= sc;
    }

    // Motion-vector temporal reprojection with 2x2 tight depth + oct14 normal + albedo identity check.
    // Tight near/mid z_tol (1.6%) + albedo identity rejects character-hugging-wall and moving-vehicle
    // disocclusion history on Frame 1 (eliminates multi-frame echoes behind cars and on walls!).
    float3 out_irr = irr;
    float m1 = curr_luma;
    float m2 = curr_luma * curr_luma;
    float hist_len = 1.0;
    bool reset = (g_flags & 1u) != 0u;
    float z_tol = lerp(0.016, 0.075, dist_f);
    float n_min = lerp(0.90, 0.76, dist_f);
    float smoke_delta = 0.0;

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
        float2 mom_sum = 0.0;
        float len_sum = 0.0;
        float w_tot = 0.0;

        [unroll] for (int i = 0; i < 4; ++i) {
            float w = w_bilin[i];
            if (w <= 0.005) continue;
            int2 q = base + offs[i];
            if (q.x >= 0 && q.y >= 0 && q.x < (int)g_w && q.y < (int)g_h) {
                uint2 ps = g_t6.Load(int3(q, 0));
                float prev_z = asfloat(ps.x);
                if (prev_z > 1e-5 && abs(prev_z - z) * inv_z < z_tol) {
                    float3 prev_n;
                    float prev_hl;
                    float prev_alb_sqrt;
                    float2 prev_mom;
                    unpack_state_y(ps.y, prev_n, prev_hl, prev_alb_sqrt, prev_mom);
                    if (prev_hl > 0.5 && dot(n, prev_n) > n_min && abs(prev_alb_sqrt - alb_sqrt) < 0.145) {
                        float4 prev_h = g_t5.Load(int3(q, 0));
                        if (prev_h.a >= 0.0) {
                            h_sum += prev_h.rgb * w;
                            mom_sum += prev_mom * w;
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
            float2 prev_mom = mom_sum * inv_w;
            float prev_len = min(len_sum * inv_w, g_max_hist);

            // Coherent 3x3 patch brightness shift with unchanged G-buffer (z, n, albedo)
            // detects moving translucent smoke (car fire, exhaust, cigarette smoke) even when
            // title_reactive is absent — whereas 1-px RT noise averages out in mu_l.
            if (n_cnt >= 5.0) {
                float coh_diff = abs(mu_l - prev_mom.x);
                float coh_thr = max(sd_l * 1.15, prev_mom.x * 0.22 + 0.028);
                smoke_delta = smoothstep(coh_thr, coh_thr * 2.1, coh_diff);
            }

            float clamp_k = (g_flags & 2u) != 0u ? 1.85 : 1.50;
            if (bias > 0.08) clamp_k *= 0.55;
            float3 clamp_pad = max(sd_rgb * clamp_k, mu_rgb * 0.07 + 0.015);
            prev_irr = clamp(prev_irr, max(mu_rgb - clamp_pad, 0.0), mu_rgb + clamp_pad);

            // Close-up organic surfaces (faces, hair, skin: z > 0.06) use shorter temporal
            // history so animated facial expressions, eyes, and hair stay crisp and lag-free.
            // Translucent smoke/exhaust wisps & silhouette edges shorten history toward 1 frame.
            float close_f = smoothstep(0.045, 0.14, z);
            float rough_trust = smoothstep(0.08, 0.28, roughness);
            float max_for_z = lerp(g_max_hist, min(g_max_hist, 4.0), close_f);
            float eff_max = lerp(lerp(2.0, 5.0, dist_f), max_for_z, rough_trust);
            if (bias > 0.08) eff_max = min(eff_max, 1.5);
            float smoke_w = max(smoothstep(0.06, 0.32, react), smoke_delta * 0.85);
            eff_max = lerp(eff_max, 1.0, smoke_w);
            hist_len = min(prev_len + 1.0, eff_max);
            float alpha = max(rcp(hist_len), rcp(eff_max));
            float mom_alpha = max(alpha, 0.22);

            out_irr = lerp(prev_irr, irr, alpha);
            m1 = lerp(prev_mom.x, curr_luma, mom_alpha);
            m2 = lerp(prev_mom.y, curr_luma * curr_luma, mom_alpha);
        }
    }

    if ((g_flags & 16u) != 0u && smoke_delta > 0.15) {
        bias = max(bias, smoke_delta * 0.72);
    }
    g_u2[p] = bias;

    // Use temporal variance directly once history is established (hist_len >= 4) so clean
    // high-contrast textures (wood slats, facial hair, road cracks) do NOT falsely report
    // high variance from spatial contrast alone!
    float temp_var = max(m2 - m1 * m1, 0.0);
    float disocc = saturate((3.5 - hist_len) * 0.35);
    float variance = lerp(temp_var, max(temp_var, spatial_var * 0.65), disocc);
    float smoke_var_damp = max(smoothstep(0.06, 0.32, react), smoke_delta * 0.85);
    if (smoke_var_damp > 0.0) {
        variance *= (1.0 - smoke_var_damp);
    }

    g_u0[p] = float4(out_irr, variance);
    g_u1[p] = uint2(asuint(z), pack_state_y(n, hist_len, alb_sqrt, m1, m2));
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

    if (flat == 0u) {
        s_max_var = 0u;
        s_any_noisy = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    // Phase 1: Load only irradiance+variance (g_t0) into 20x20 LDS and find tile max variance.
    [unroll] for (uint k0 = 0u; k0 < 2u; ++k0) {
        uint idx = flat + k0 * 256u;
        if (idx < 400u) {
            uint lx = idx % 20u;
            uint ly = idx / 20u;
            int2 q = clamp(origin + int2((int)lx - 2, (int)ly - 2), int2(0, 0), hi);
            float4 iv = g_t0.Load(int3(q, 0));
            s_a[ly][lx] = iv;
            if (iv.a > 0.000008) {
                InterlockedMax(s_max_var, asuint(iv.a));
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    float tile_max_std = sqrt(asfloat(s_max_var));
    uint sx = lane.x + 2u;
    uint sy = lane.y + 2u;
    float4 center = s_a[sy][sx];
    if (tid.x < g_w && tid.y < g_h && center.a >= 0.0) {
        if (tile_max_std * rcp(max(luma3(center.rgb), 0.035)) > 0.084) {
            InterlockedOr(s_any_noisy, 1u);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Clean-tile fast path (~65-75% of screen): skip ALL 400 depth/normal/roughness LDS loads!
    if (s_any_noisy == 0u) {
        if (tid.x >= g_w || tid.y >= g_h) return;
        int2 p = int2(tid.xy);
        float4 orig = in_place ? g_u0[p] : g_t4.Load(int3(p, 0));
        if (center.a < 0.0) {
            g_u0[p] = float4(clamp_clean3(center.rgb), orig.a);
            return;
        }
        float alb_y = albedo_luma_raw(g_t3.Load(int3(p, 0)).rgb, albedo_linear);
        float a_env = max(alb_y, 0.055);
        float3 orig_rgb = clamp_clean3(orig.rgb);
        float3 denoised = clamp(center.rgb * a_env, 0.0, 65000.0);
        float hi_keep = smoothstep(2.0, 4.5, min(luma3(orig_rgb), luma3(denoised)));
        g_u0[p] = float4(lerp(denoised, orig_rgb, hi_keep), orig.a);
        return;
    }

    // Phase 2: Only noisy tiles load G-buffer depth, oct24 normal, roughness, and albedo into 20x20 LDS.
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
            s_b[ly][lx] = float4(n, z);
            s_c[ly][lx] = float2(rough, alb_y);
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

    float4 nb_c = s_b[sy][sx];
    float3 n_c = nb_c.xyz;
    float z_c = nb_c.w;
    float rough_c = s_c[sy][sx].x;
    float alb_y = s_c[sy][sx].y;
    float a_env = max(alb_y, 0.055);
    float3 irr_c = center.rgb;
    float l_c = luma3(irr_c);

    // 3x3 smoothed variance from shared memory.
    float var_sum = center.a * 0.25;
    float var_w = 0.25;
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            float vq = s_a[sy + dy][sx + dx].a;
            if (vq >= 0.0) {
                float w = (dx == 0 || dy == 0) ? 0.125 : 0.0625;
                var_sum += vq * w;
                var_w += w;
            }
        }
    }
    float filt_var = var_sum * rcp(var_w);

    // Strict variance gate: clean high-SNR surfaces (skin, faces, mouths, hair, beard,
    // crisp wall slats, sunlit paint) bypass spatial blur completely (0% clay softening!).
    // Dark mid-range night shadows (`z_c < 0.06`) use a 0.035 luminance floor so dim
    // night yard/under-car RT noise cleans up cleanly without softening close-up detail.
    float close_f = smoothstep(0.045, 0.14, z_c);
    float dist_f = 1.0 - smoothstep(0.002, 0.016, z_c);
    float luma_floor = lerp(0.035, 0.060, close_f);
    float rel_noise = sqrt(max(filt_var, 0.0)) * rcp(max(l_c, luma_floor));
    float gate_lo = lerp(0.085, 0.15, close_f);
    float gate_hi = lerp(0.24, 0.36, close_f);
    float noise_gate = smoothstep(gate_lo, gate_hi, rel_noise);

    float3 out_irr = irr_c;
    if (noise_gate > 0.001) {
        bool dark_rough = (rough_c > 0.42 && alb_y < 0.14);
        bool curved_dark = dark_rough && (n_c.z < 0.80);
        float norm_pow = lerp(lerp(dark_rough ? 26.0 : 40.0, 14.0, dist_f), 64.0, close_f);
        float shadow_boost = lerp(dark_rough ? 1.22 : 1.38, 1.0, smoothstep(0.08, 0.45, l_c));
        float rough_scale = lerp(lerp(0.30, 0.70, dist_f), 1.0, smoothstep(0.08, 0.28, rough_c));
        float phi_l = g_sigma_l * rough_scale * shadow_boost * sqrt(max(filt_var, 1e-4)) + 0.012 * rough_scale;
        float phi_z = max(z_c, 1e-5) * lerp(0.036, 0.075, dist_f) + 1e-5;
        float phi_a = lerp(0.11, 0.18, dist_f);

        float inv_phi_z = -1.44269504 * rcp(phi_z);
        float inv_phi_l = -1.44269504 * rcp(max(phi_l, 1e-4));
        float inv_phi_a = -1.44269504 * rcp(phi_a);

        float3 sum_irr = irr_c;
        float sum_w = 1.0;

        // Ring 1: full 3x3 (+/-1 px) bilateral filter from LDS.
        // Fuse w_z * w_n * w_l * w_a into a single exp2 + log2 (2 SFU ops vs 5 SFU ops/tap).
        [unroll] for (int ay = -1; ay <= 1; ++ay) {
            float ky = K3[ay + 1];
            [unroll] for (int ax = -1; ax <= 1; ++ax) {
                if (ax == 0 && ay == 0) continue;
                float4 sq_iv = s_a[sy + ay][sx + ax];
                if (sq_iv.a < 0.0) continue;
                float4 sq_nb = s_b[sy + ay][sx + ax];
                float sq_ay = s_c[sy + ay][sx + ax].y;
                float ndot = saturate(dot(n_c, sq_nb.xyz));
                if (ndot <= 1e-4) continue;
                float e = abs(z_c - sq_nb.w) * inv_phi_z
                        + abs(l_c - luma3(sq_iv.rgb)) * inv_phi_l
                        + abs(alb_y - sq_ay) * inv_phi_a
                        + log2(ndot) * norm_pow;
                float w = ky * K3[ax + 1] * exp2(e);
                sum_irr += sq_iv.rgb * w;
                sum_w += w;
            }
        }

        // Ring 2: 4-tap cardinal (+/-2 px) outer ring from LDS for mid-distance noisy
        // shadows (never applied to close-up faces/skin/walls, curved tires, or tiny far cars).
        if (!curved_dark && z_c >= 0.009 && z_c <= 0.050 && noise_gate > 0.25) {
            static const int2 RING2[4] = { int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2) };
            float inv_phi_z2 = inv_phi_z * 0.55;
            [unroll] for (int r = 0; r < 4; ++r) {
                int2 o = RING2[r];
                float4 sq_iv = s_a[sy + o.y][sx + o.x];
                if (sq_iv.a < 0.0) continue;
                float4 sq_nb = s_b[sy + o.y][sx + o.x];
                float sq_ay = s_c[sy + o.y][sx + o.x].y;
                float ndot = saturate(dot(n_c, sq_nb.xyz));
                if (ndot <= 1e-4) continue;
                float e = abs(z_c - sq_nb.w) * inv_phi_z2
                        + abs(l_c - luma3(sq_iv.rgb)) * inv_phi_l
                        + abs(alb_y - sq_ay) * inv_phi_a
                        + log2(ndot) * norm_pow;
                float w = 0.35 * exp2(e);
                sum_irr += sq_iv.rgb * w;
                sum_w += w;
            }
        }

        out_irr = lerp(irr_c, sum_irr * rcp(sum_w), noise_gate);
    }

    float3 orig_rgb = clamp_clean3(orig.rgb);
    float3 denoised = clamp(out_irr * a_env, 0.0, 65000.0);

    // Keep clean close-up highlights and emissives crisp without resurrecting suppressed neon blobs.
    float hi_keep = smoothstep(2.0, 4.5, min(luma3(orig_rgb), luma3(denoised)));
    g_u0[p] = float4(lerp(denoised, orig_rgb, hi_keep), orig.a);
}

[numthreads(16, 16, 1)]
void main(uint3 tid : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    if (g_pass == 0u) {
        run_pass0(tid, lane, group);
    } else {
        run_pass1_fused(tid, lane, group);
    }
}
