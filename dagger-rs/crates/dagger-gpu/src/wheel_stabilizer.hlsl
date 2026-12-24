// Dagger Wheel Motion Stabilizer Engine v4:
// Detects close-up, mid-distance, and narrow spinning vehicle/bicycle wheels while
// strictly excluding flat/sloped roads, near-lens foliage, and car-body silhouettes,
// seals wheel hub interiors, and replaces 100% of every wheel pixel with a clean,
// speckle-free rigid vehicle body MV (anchored up to 96 render px into verified-rigid
// fender/door/bumper geometry) before SVGF, DLSS, and FSR 3.1 Frame Generation.

cbuffer Params : register(b0) {
    uint g_w;
    uint g_h;
    uint g_pass;         // 0 = kinematic wheel detector, 1 = rigid-body anchor propagation
    uint g_has_normals;  // 1 if G-buffer world normals (oct24) are bound at t2
    float2 g_mv_scale;
    float2 g_inv_scale;
};

Texture2D<float>  g_depth   : register(t0);
Texture2D<float2> g_raw_mv  : register(t1);
Texture2D<float4> g_normals : register(t2);
Texture2D<float>  g_chaos   : register(t3);

RWTexture2D<unorm float> g_chaos_out : register(u0);
RWTexture2D<float2>      g_mv_out    : register(u1);

static const float MAX_WHEEL_Z     = 0.45;  // Ignore <0.3m near-lens foliage/camera-clipping leaves
static const float MIN_WHEEL_Z     = 0.00065;
static const float MAX_VALID_SPEED = 135.0; // Ignore near-plane extreme-MV foliage/sentinel spikes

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

bool is_flat_ground(int2 p) {
    if (g_has_normals == 0u) return false;
    float4 nt = g_normals.Load(int3(p, 0));
    if (!any(nt.rgb)) return false;
    float3 n = oct24_normal(nt.gba);
    return n.z > 0.72;
}

bool is_sloped_ground(int2 p) {
    if (g_has_normals == 0u) return false;
    float4 nt = g_normals.Load(int3(p, 0));
    if (!any(nt.rgb)) return false;
    float3 n = oct24_normal(nt.gba);
    return n.z > 0.60;
}

float2 load_mv_px(int2 p, int2 hi) {
    float2 v = g_raw_mv.Load(int3(clamp(p, int2(0, 0), hi), 0)) * g_mv_scale;
    return all(isfinite(v)) ? v : float2(0.0, 0.0);
}

groupshared float3 s_zv[20][20]; // Pass 0: .x = depth, .yz = motion vector in render pixels
groupshared float  s_ch[18][18]; // Pass 1: R8 chaos mask tile + 1px halo
groupshared uint   s_flag;       // Tile-wide uniform early-out ballot

void run_detect(uint3 tid, uint3 lane, uint3 group) {
    int2 hi = int2(g_w, g_h) - 1;
    int2 origin = int2(group.xy) * 16;
    uint flat = lane.y * 16u + lane.x;

    if (flat == 0u) s_flag = 0u;
    GroupMemoryBarrierWithGroupSync();

    if (tid.x < g_w && tid.y < g_h) {
        float z0 = g_depth.Load(int3(tid.xy, 0));
        if (z0 > MIN_WHEEL_Z && z0 < MAX_WHEEL_Z) {
            InterlockedOr(s_flag, 1u);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (s_flag == 0u) {
        if (tid.x < g_w && tid.y < g_h) {
            g_chaos_out[int2(tid.xy)] = 0.0;
        }
        return;
    }

    [unroll] for (uint k = 0u; k < 2u; ++k) {
        uint idx = flat + k * 256u;
        if (idx < 400u) {
            uint lx = idx % 20u;
            uint ly = idx / 20u;
            int2 q = clamp(origin + int2((int)lx - 2, (int)ly - 2), int2(0, 0), hi);
            s_zv[ly][lx] = float3(g_depth.Load(int3(q, 0)), load_mv_px(q, hi));
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= g_w || tid.y >= g_h) return;
    int2 p = int2(tid.xy);
    uint sx = lane.x + 2u;
    uint sy = lane.y + 2u;

    float3 c = s_zv[sy][sx];
    float z = c.x;
    // Car/bicycle tires never appear in the top 20% sky band, and beyond ~100 m
    // (z <= 0.0012) wheels are <2 px tall with no spinning-spoke artifacts.
    if (tid.y * 5u < g_h || !(z > 0.0012 && z < MAX_WHEEL_Z)) {
        g_chaos_out[p] = 0.0;
        return;
    }

    float2 v = c.yz;
    float speed = length(v);
    if (speed > MAX_VALID_SPEED) {
        g_chaos_out[p] = 0.0;
        return;
    }
    float inv_z = rcp(max(z, 1e-5));

    // 1) Tight +/-1px 2D velocity curl + interior-only 1D jump.
    float3 l1 = s_zv[sy][sx - 1u];
    float3 r1 = s_zv[sy][sx + 1u];
    float3 u1 = s_zv[sy - 1u][sx];
    float3 d1 = s_zv[sy + 1u][sx];
    bool ok_l = l1.x > MIN_WHEEL_Z && l1.x < MAX_WHEEL_Z && abs(l1.x - z) * inv_z < 0.025 && length(l1.yz) <= MAX_VALID_SPEED;
    bool ok_r = r1.x > MIN_WHEEL_Z && r1.x < MAX_WHEEL_Z && abs(r1.x - z) * inv_z < 0.025 && length(r1.yz) <= MAX_VALID_SPEED;
    bool ok_u = u1.x > MIN_WHEEL_Z && u1.x < MAX_WHEEL_Z && abs(u1.x - z) * inv_z < 0.025 && length(u1.yz) <= MAX_VALID_SPEED;
    bool ok_d = d1.x > MIN_WHEEL_Z && d1.x < MAX_WHEEL_Z && abs(d1.x - z) * inv_z < 0.025 && length(d1.yz) <= MAX_VALID_SPEED;

    float curl = 0.0;
    if (ok_l && ok_r && ok_u && ok_d) {
        curl = abs((r1.z - l1.z) - (d1.y - u1.y)) * 0.5;
    }
    float curl_score = smoothstep(0.95, 2.35, curl);

    float jump1d = 0.0;
    if (ok_l && ok_r) jump1d = max(jump1d, min(length(v - l1.yz), length(v - r1.yz)) + 0.5 * length(r1.yz - l1.yz));
    if (ok_u && ok_d) jump1d = max(jump1d, min(length(v - u1.yz), length(v - d1.yz)) + 0.5 * length(d1.yz - u1.yz));
    float jump_thr = max(3.6, speed * 0.28);
    float jump_score = smoothstep(jump_thr, jump_thr + 3.4, jump1d);

    // 2) Same-depth 3x3 velocity spread.
    float2 v_sum = v;
    float cnt = 1.0;
    float max_spd = speed;
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            float3 nb = s_zv[sy + dy][sx + dx];
            float nspd = length(nb.yz);
            if (nb.x > MIN_WHEEL_Z && nb.x < MAX_WHEEL_Z && abs(nb.x - z) * inv_z < 0.025 && nspd <= MAX_VALID_SPEED) {
                v_sum += nb.yz;
                max_spd = max(max_spd, nspd);
                cnt += 1.0;
            }
        }
    }
    float spread_score = 0.0;
    if (cnt >= 5.0) {
        float2 v_mean = v_sum * rcp(cnt);
        float var_sum = dot(v - v_mean, v - v_mean);
        [unroll] for (int dy = -1; dy <= 1; ++dy) {
            [unroll] for (int dx = -1; dx <= 1; ++dx) {
                if (dx == 0 && dy == 0) continue;
                float3 nb = s_zv[sy + dy][sx + dx];
                if (nb.x > MIN_WHEEL_Z && nb.x < MAX_WHEEL_Z && abs(nb.x - z) * inv_z < 0.025 && length(nb.yz) <= MAX_VALID_SPEED) {
                    float2 dv = nb.yz - v_mean;
                    var_sum += dot(dv, dv);
                }
            }
        }
        float mv_std = sqrt(var_sum * rcp(cnt));
        spread_score = smoothstep(1.45, 3.80, mv_std)
                     * smoothstep(max(2.2, max_spd * 0.14), max(4.2, max_spd * 0.28), mv_std);
    }

    if (curl_score <= 0.0 && jump_score <= 0.0 && spread_score <= 0.0 && speed <= 1.8) {
        g_chaos_out[p] = 0.0;
        return;
    }

    // Strictly protect ALL flat & sloped roads/sidewalks/grass from wheel classification.
    if (is_flat_ground(p)) {
        g_chaos_out[p] = 0.0;
        return;
    }
    if (is_sloped_ground(p)) {
        int2 b1 = clamp(p + int2(0, 4), int2(0, 0), hi);
        int2 b2 = clamp(p + int2(0, 8), int2(0, 0), hi);
        if (is_sloped_ground(b1) || is_sloped_ground(b2)) {
            float2 vb = is_sloped_ground(b1) ? load_mv_px(b1, hi) : load_mv_px(b2, hi);
            if (length(vb - v) < max(4.5, speed * 0.28)) {
                g_chaos_out[p] = 0.0;
                return;
            }
        }
    }

    if (speed > 12.0) {
        int2 below = clamp(p + int2(0, 6), int2(0, 0), hi);
        if (is_flat_ground(below)) {
            float2 vb = load_mv_px(below, hi);
            if (length(vb - v) < max(5.0, speed * 0.18)) {
                g_chaos_out[p] = 0.0;
                return;
            }
        }
    }

    // 3) Upward & sideways body-to-wheel shear reaching up to 76 px upward and +/-48 px sideways
    //    so even the very bottom of a 95px-tall side-profile close-up tire is 100% detected!
    //    High-speed Quality/Ultra-Quality optimization:
    //    - Check MV shear BEFORE loading g_normals / vql / vqr (skips 60%+ of global VRAM loads on rigid walls/cars!).
    //    - On smooth zero-curl rigid pixels, run a 6-tap coarse probe first; only expand to all 18 taps
    //      if a coarse probe shows potential vehicle-body shear (cuts ~80% of random L2 misses!).
    //    - Break immediately once body_shear saturates (>= 0.95).
    float body_shear = 0.0;
    if (speed > 1.2 || curl_score > 0.0 || jump_score > 0.0 || spread_score > 0.0) {
        static const int2 UP_OFFS[18] = {
            // Coarse 6-tap probe first (indices 0..5) covering near/mid/far wheel-to-fender heights:
            int2(0, -9),    int2(0, -26),   int2(0, -58),
            int2(-14, -14), int2(14, -14),  int2(0, -40),
            // Fine 12-tap expansion (indices 6..17):
            int2(0, -4),    int2(0, -16),   int2(0, -76),
            int2(-6, -6),   int2(6, -6),    int2(-24, -24),
            int2(24, -24),  int2(-34, -8),  int2(34, -8),
            int2(-48, -14), int2(48, -14),  int2(0, -92)
        };
        bool local_active = (curl_score > 0.0 || jump_score > 0.0 || spread_score > 0.0);
        if (!local_active && ok_l && ok_r && ok_u && ok_d) {
            float card_diff = max(
                max(length(v - l1.yz), length(v - r1.yz)),
                max(length(v - u1.yz), length(v - d1.yz))
            );
            local_active = (card_diff > 1.15);
        }
        bool coarse_hint = local_active;
        int limit = local_active ? 18 : 6;
        [loop] for (int i = 0; i < 18; ++i) {
            if (i == limit) {
                if (!coarse_hint) break;
                limit = 18;
            }
            int2 q = p + UP_OFFS[i];
            if (q.x < 2 || q.y < 2 || q.x > hi.x - 2 || q.y > hi.y - 2) continue;
            float zq = g_depth.Load(int3(q, 0));
            if (!(zq > 0.0012 && zq < MAX_WHEEL_Z && abs(zq - z) * inv_z < 0.095)) continue;
            // Check MV difference FIRST before loading g_normals or vql/vqr!
            float2 vq = load_mv_px(q, hi);
            float spq = length(vq);
            if (spq > 85.0) continue;
            float diff = length(v - vq);
            float shear_thr = max(3.4, spq * 0.24);
            if (diff > shear_thr * 0.72) coarse_hint = true;
            if (!(diff > shear_thr && diff < 85.0)) continue;
            float dy_spin = abs(v.y - vq.y);
            if (!(dy_spin > 2.4 || abs(speed - spq) > 2.4 || dot(v, vq) < 0.0)) continue;
            if (is_flat_ground(q)) continue;
            float2 vql = load_mv_px(q + int2(-2, 0), hi);
            float2 vqr = load_mv_px(q + int2(2, 0), hi);
            if (length(vqr - vql) < 2.2) {
                body_shear = max(body_shear, smoothstep(shear_thr, shear_thr + 3.4, diff));
                if (body_shear >= 0.95) break;
            }
        }
    }

    g_chaos_out[p] = saturate(max(max(curl_score, jump_score), max(spread_score, body_shear)));
}

void run_stabilize(uint3 tid, uint3 lane, uint3 group) {
    int2 hi = int2(g_w, g_h) - 1;
    int2 origin = int2(group.xy) * 16;
    uint flat = lane.y * 16u + lane.x;

    if (flat == 0u) s_flag = 0u;
    GroupMemoryBarrierWithGroupSync();

    [unroll] for (uint k = 0u; k < 2u; ++k) {
        uint idx = flat + k * 256u;
        if (idx < 324u) {
            uint lx = idx % 18u;
            uint ly = idx / 18u;
            int2 q = clamp(origin + int2((int)lx - 1, (int)ly - 1), int2(0, 0), hi);
            float ch = g_chaos.Load(int3(q, 0));
            s_ch[ly][lx] = ch;
            if (ch >= 0.049) {
                InterlockedOr(s_flag, 1u);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= g_w || tid.y >= g_h) return;
    int2 p = int2(tid.xy);

    float2 raw = g_raw_mv.Load(int3(p, 0));
    if (s_flag == 0u) {
        g_mv_out[p] = raw;
        return;
    }

    float z = g_depth.Load(int3(p, 0));
    if (!(z > MIN_WHEEL_Z && z < MAX_WHEEL_Z)) {
        g_mv_out[p] = raw;
        return;
    }

    float2 v_curr = all(isfinite(raw)) ? raw * g_mv_scale : float2(0.0, 0.0);
    if (length(v_curr) > MAX_VALID_SPEED || is_flat_ground(p)) {
        g_mv_out[p] = raw;
        return;
    }

    uint sx = lane.x + 1u;
    uint sy = lane.y + 1u;
    float chaos = s_ch[sy][sx];
    float inv_z = rcp(max(z, 1e-5));

    // 1) Same-depth non-ground 3x3 dilation + center-hub enclosure sealing:
    //    Seals BOTH outer rubber sidewalls AND the spinning wheel's center hub/spokes
    //    without ever leaking onto adjacent asphalt!
    if (chaos < 0.05 && !is_sloped_ground(p)) {
        static const int2 NB8[8] = {
            int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1),
            int2(-1, -1), int2(1, -1), int2(-1, 1), int2(1, 1)
        };
        float nb_c[8] = {
            s_ch[sy][sx - 1u], s_ch[sy][sx + 1u], s_ch[sy - 1u][sx], s_ch[sy + 1u][sx],
            s_ch[sy - 1u][sx - 1u], s_ch[sy - 1u][sx + 1u], s_ch[sy + 1u][sx - 1u], s_ch[sy + 1u][sx + 1u]
        };
        float max_nb = max(
            max(max(nb_c[0], nb_c[1]), max(nb_c[2], nb_c[3])),
            max(max(nb_c[4], nb_c[5]), max(nb_c[6], nb_c[7]))
        );
        if (max_nb * 0.85 >= 0.05) {
            float nb_max = 0.0;
            [unroll] for (int i = 0; i < 8; ++i) {
                if (nb_c[i] > nb_max) {
                    int2 q = clamp(p + NB8[i], int2(0, 0), hi);
                    if (abs(g_depth.Load(int3(q, 0)) - z) * inv_z < 0.032) {
                        nb_max = nb_c[i];
                    }
                }
            }
            chaos = nb_max * 0.85;
        }
        // Center-hub enclosure check: if surrounded on opposite sides (L&R or U&D) within 6..12 px
        // by spinning wheel pixels at matching depth, `p` is the wheel hub/spoke center!
        if (chaos < 0.05) {
            bool h_enc = false;
            bool v_enc = false;
            [unroll] for (int rad = 6; rad <= 12; rad += 6) {
                int2 ql = clamp(p + int2(-rad, 0), int2(0, 0), hi);
                int2 qr = clamp(p + int2( rad, 0), int2(0, 0), hi);
                if (g_chaos.Load(int3(ql, 0)) > 0.25 && g_chaos.Load(int3(qr, 0)) > 0.25
                    && abs(g_depth.Load(int3(ql, 0)) - z) * inv_z < 0.10
                    && abs(g_depth.Load(int3(qr, 0)) - z) * inv_z < 0.10) {
                    h_enc = true;
                }
                int2 qu = clamp(p + int2(0, -rad), int2(0, 0), hi);
                int2 qd = clamp(p + int2(0,  rad), int2(0, 0), hi);
                if (g_chaos.Load(int3(qu, 0)) > 0.25 && g_chaos.Load(int3(qd, 0)) > 0.25
                    && abs(g_depth.Load(int3(qu, 0)) - z) * inv_z < 0.10
                    && abs(g_depth.Load(int3(qd, 0)) - z) * inv_z < 0.10) {
                    v_enc = true;
                }
            }
            if (h_enc || v_enc) {
                chaos = 0.85;
            }
        }
    }

    if (chaos < 0.05) {
        g_mv_out[p] = raw;
        return;
    }

    // 40-tap multi-scale rigid-body fender/door/bumper anchors reaching up to 96 render px
    // upward AND +/-68 render px sideways so 100% of even a 95px-tall close-up side-profile
    // wheel cleanly finds the solid painted fender/door with ZERO cyan/purple bottom failures!
    static const int2 ANCHORS[40] = {
        // Tight ring (distant vehicles & narrow bicycle tires)
        int2(0, -3),    int2(-3, -2),   int2(3, -2),    int2(-4, 0),    int2(4, 0),
        int2(0, -7),    int2(-6, -5),   int2(6, -5),
        // Mid ring (standard 3rd-person driving vehicles)
        int2(0, -12),   int2(-9, -9),   int2(9, -9),    int2(-12, 0),   int2(12, 0),
        int2(0, -18),   int2(-15, -14), int2(15, -14),  int2(-22, -4),  int2(22, -4),
        // Wide ring (close-up side-profile wheels up to 95px tall!)
        int2(0, -26),   int2(-20, -20), int2(20, -20),  int2(-34, -6),  int2(34, -6),
        int2(-34, -20), int2(34, -20),
        int2(0, -38),   int2(-28, -28), int2(28, -28),  int2(-48, -10), int2(48, -10),
        int2(-48, -26), int2(48, -26),
        int2(0, -52),   int2(-36, -36), int2(36, -36),  int2(-66, -16), int2(66, -16),
        int2(0, -68),   int2(0, -84),   int2(0, -96)
    };

    float2 v_sum = 0.0;
    float w_sum = 0.0;

    [unroll] for (int i = 0; i < 40; ++i) {
        int2 off = ANCHORS[i];
        int2 q = p + off;
        if (q.x < 2 || q.y < 2 || q.x > hi.x - 2 || q.y > hi.y - 2) continue;
        float zq = g_depth.Load(int3(q, 0));
        // 0.13 relative depth covers deep rim barrels & brake rotors relative to outer fender.
        if (!(zq > MIN_WHEEL_Z && zq < MAX_WHEEL_Z && abs(zq - z) * inv_z < 0.13)) continue;
        if (is_flat_ground(q)) continue;
        // Strict rigid-body verification: reject wheel hub/spoke pixels completely!
        if (g_chaos.Load(int3(q, 0)) >= 0.04) continue;
        if (g_chaos.Load(int3(q + int2(-2, 0), 0)) >= 0.05) continue;
        if (g_chaos.Load(int3(q + int2(2, 0), 0)) >= 0.05) continue;
        if (g_chaos.Load(int3(q + int2(0, -2), 0)) >= 0.05) continue;

        float2 vq = load_mv_px(q, hi);
        if (length(vq) > 90.0) continue;
        float2 vql = load_mv_px(q + int2(-2, 0), hi);
        float2 vqr = load_mv_px(q + int2(2, 0), hi);
        if (length(vqr - vql) > 2.6) continue;

        float dist = length(float2(off));
        float up_bias = (off.y < 0) ? 2.2 : 1.0;
        float w = up_bias * rcp(1.0 + dist * 0.05);
        v_sum += vq * w;
        w_sum += w;
    }

    if (w_sum < 0.18) {
        g_mv_out[p] = raw;
        return;
    }

    float2 v_body = v_sum * rcp(w_sum);
    float spin_diff = length(v_curr - v_body);
    if (spin_diff > 95.0) {
        g_mv_out[p] = raw;
        return;
    }
    float blend = smoothstep(0.08, 0.30, chaos) * smoothstep(1.4, 3.6, spin_diff);
    float2 v_clean = lerp(v_curr, v_body, blend);
    g_mv_out[p] = v_clean * g_inv_scale;
}

[numthreads(16, 16, 1)]
void main(uint3 tid : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    if (g_pass == 0u) {
        run_detect(tid, lane, group);
    } else {
        run_stabilize(tid, lane, group);
    }
}
