// Dagger Wheel Motion Stabilizer Engine v2:
// Detects both close-up and small/mid-distance spinning vehicle tires/rims
// (high +/-1px curl, local 5x5 spread, or upward body-to-wheel shear) and
// stabilizes their motion vectors to the rigid vehicle body velocity v_body
// before SVGF, DLSS, and FSR 3.1 Frame Generation.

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
    return n.z > 0.86;
}

float2 load_mv_px(int2 p, int2 hi) {
    float2 v = g_raw_mv.Load(int3(clamp(p, int2(0, 0), hi), 0)) * g_mv_scale;
    return all(isfinite(v)) ? v : float2(0.0, 0.0);
}

groupshared float3 s_zv[20][20]; // Pass 0: .x = depth, .yz = motion vector in render pixels
groupshared float  s_ch[18][18]; // Pass 1: R8 chaos mask tile + 1px halo
groupshared uint   s_flag;       // Tile-wide uniform early-out ballot (Pass 0 near-depth, Pass 1 any-chaos)

void run_detect(uint3 tid, uint3 lane, uint3 group) {
    int2 hi = int2(g_w, g_h) - 1;
    int2 origin = int2(group.xy) * 16;
    uint flat = lane.y * 16u + lane.x;

    // Fast tile-wide sky / far-horizon early-out: skip loading 400 motion vectors
    // and all curl/variance math when no pixel in this 16x16 tile has z > 0.0065.
    if (flat == 0u) s_flag = 0u;
    GroupMemoryBarrierWithGroupSync();

    if (tid.x < g_w && tid.y < g_h) {
        float z0 = g_depth.Load(int3(tid.xy, 0));
        if (z0 > 0.0065 && z0 <= 1.0) {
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
    // Skip sky and distant small vehicles (z < 0.0065) where an entire car is only
    // ~8-12 px tall so distant car MVs are never smeared by wheel-curl detection.
    if (!(z > 0.0065 && z <= 1.0)) {
        g_chaos_out[p] = 0.0;
        return;
    }

    float2 v = c.yz;
    float speed = length(v);
    float inv_z = rcp(max(z, 1e-5));

    // 1) Tight +/-1px 2D velocity curl (catches both large close-up wheels AND small
    //    6-12 px trailer / NPC traffic wheels without crossing silhouettes!).
    float3 l1 = s_zv[sy][sx - 1u];
    float3 r1 = s_zv[sy][sx + 1u];
    float3 u1 = s_zv[sy - 1u][sx];
    float3 d1 = s_zv[sy + 1u][sx];
    bool ok_h = abs(l1.x - z) * inv_z < 0.052 && abs(r1.x - z) * inv_z < 0.052;
    bool ok_v = abs(u1.x - z) * inv_z < 0.052 && abs(d1.x - z) * inv_z < 0.052;
    float curl = 0.0;
    if (ok_h && ok_v) {
        curl = abs((r1.z - l1.z) - (d1.y - u1.y)) * 0.5;
    }
    float curl_score = smoothstep(0.45, 1.65, curl);

    // 2) Same-depth 3x3 + cross velocity spread (fast, zero silhouette bleed on small tires).
    float2 v_sum = v;
    float cnt = 1.0;
    float max_spd = speed;
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            float3 nb = s_zv[sy + dy][sx + dx];
            if (nb.x > 1e-5 && abs(nb.x - z) * inv_z < 0.052) {
                v_sum += nb.yz;
                max_spd = max(max_spd, length(nb.yz));
                cnt += 1.0;
            }
        }
    }
    float2 v_mean = v_sum * rcp(cnt);
    float var_sum = dot(v - v_mean, v - v_mean);
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            float3 nb = s_zv[sy + dy][sx + dx];
            if (nb.x > 1e-5 && abs(nb.x - z) * inv_z < 0.052) {
                float2 dv = nb.yz - v_mean;
                var_sum += dot(dv, dv);
            }
        }
    }
    float mv_std = sqrt(var_sum * rcp(cnt));
    float spread_score = smoothstep(0.85, 2.80, mv_std)
                       * smoothstep(max(1.4, max_spd * 0.09), max(3.0, max_spd * 0.22), mv_std);

    // Fast early-out before any G-buffer normal load on calm non-wheel pixels (~85% of screen).
    if (curl_score <= 0.0 && spread_score <= 0.0 && speed <= 1.8) {
        g_chaos_out[p] = 0.0;
        return;
    }

    // Protect flat roads and sidewalks from ever being flagged as wheels.
    if (is_flat_ground(p)) {
        int2 below = clamp(p + int2(0, 5), int2(0, 0), hi);
        if (is_flat_ground(below)) {
            float2 vb = load_mv_px(below, hi);
            if (length(vb - v) < max(3.5, speed * 0.30)) {
                g_chaos_out[p] = 0.0;
                return;
            }
        }
    }

    // 3) Upward same-depth body-to-wheel shear across tight & wide scales (catches both
    //    6px trailer/NPC rear tires and 30px close-up player truck rear tires).
    float body_shear = 0.0;
    if (speed > 1.8) {
        static const int2 UP_OFFS[6] = {
            int2(0, -3), int2(0, -6), int2(0, -11), int2(0, -16), int2(-4, -5), int2(4, -5)
        };
        [unroll] for (int i = 0; i < 6; ++i) {
            int2 q = p + UP_OFFS[i];
            if (q.x < 1 || q.y < 1 || q.x > hi.x - 1 || q.y > hi.y - 1) continue;
            float zq = g_depth.Load(int3(q, 0));
            if (!(zq > 1e-5 && abs(zq - z) * inv_z < 0.062)) continue;
            if (is_flat_ground(q)) continue;
            float2 vq = load_mv_px(q, hi);
            float2 vql = load_mv_px(q + int2(-1, 0), hi);
            float2 vqr = load_mv_px(q + int2(1, 0), hi);
            if (length(vqr - vql) < 1.5) {
                float diff = length(v - vq);
                float spq = length(vq);
                if (diff > 2.4 && (speed > spq + 1.6 || dot(v, vq) < 0.0)) {
                    body_shear = max(body_shear, smoothstep(2.4, 6.2, diff));
                }
            }
        }
    }

    g_chaos_out[p] = saturate(max(curl_score, max(spread_score, body_shear)));
}

void run_stabilize(uint3 tid, uint3 lane, uint3 group) {
    int2 hi = int2(g_w, g_h) - 1;
    int2 origin = int2(group.xy) * 16;
    uint flat = lane.y * 16u + lane.x;

    // Fast tile-wide early-out: load only the tiny R8 chaos mask into 18x18 LDS.
    // On ~95% of the screen (no spinning wheel in this tile), skip g_depth,
    // neighbor g_chaos loads, normal checks, and all 14 anchor lookups!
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
    if (!(z > 0.0065 && z <= 1.0)) {
        g_mv_out[p] = raw;
        return;
    }

    uint sx = lane.x + 1u;
    uint sy = lane.y + 1u;
    float chaos = s_ch[sy][sx];

    // Fast 4-neighbor cross dilation from LDS (zero extra g_chaos texture loads!).
    if (chaos < 0.05) {
        static const int2 CROSS[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
        float c0 = s_ch[sy][sx - 1u];
        float c1 = s_ch[sy][sx + 1u];
        float c2 = s_ch[sy - 1u][sx];
        float c3 = s_ch[sy + 1u][sx];
        if (max(max(c0, c1), max(c2, c3)) * 0.80 < 0.05) {
            g_mv_out[p] = raw;
            return;
        }
        if (!is_flat_ground(p)) {
            float inv_z = rcp(max(z, 1e-5));
            float nb_c[4] = { c0, c1, c2, c3 };
            float nb_max = 0.0;
            [unroll] for (int i = 0; i < 4; ++i) {
                if (nb_c[i] > nb_max) {
                    int2 q = clamp(p + CROSS[i], int2(0, 0), hi);
                    if (abs(g_depth.Load(int3(q, 0)) - z) * inv_z < 0.048) {
                        nb_max = nb_c[i];
                    }
                }
            }
            chaos = nb_max * 0.80;
        }
    }

    if (chaos < 0.05) {
        g_mv_out[p] = raw;
        return;
    }

    // Tight + wide rigid-body anchors biased upward toward fender/wheel-arch/bumper.
    static const int2 ANCHORS[14] = {
        int2(0, -2),  int2(-3, -3),  int2(3, -3),
        int2(0, -5),  int2(-5, -5),  int2(5, -5),
        int2(0, -9),  int2(-8, -8),  int2(8, -8),
        int2(0, -14), int2(-12, -6), int2(12, -6),
        int2(-6, 0),  int2(6, 0)
    };

    float inv_z = rcp(max(z, 1e-5));
    float2 v_sum = 0.0;
    float w_sum = 0.0;

    [unroll] for (int i = 0; i < 14; ++i) {
        int2 off = ANCHORS[i];
        int2 q = p + off;
        if (q.x < 0 || q.y < 0 || q.x > hi.x || q.y > hi.y) continue;
        float zq = g_depth.Load(int3(q, 0));
        if (!(zq > 1e-5 && abs(zq - z) * inv_z < 0.070)) continue;
        if (g_chaos.Load(int3(q, 0)) >= 0.12) continue;
        if (is_flat_ground(q)) continue;

        float2 vq = load_mv_px(q, hi);
        float dist = length(float2(off));
        float up_bias = (off.y < 0) ? 2.2 : 1.0;
        float w = up_bias * rcp(1.0 + dist * 0.16);
        v_sum += vq * w;
        w_sum += w;
    }

    if (w_sum < 1.10) {
        g_mv_out[p] = raw;
        return;
    }

    float2 v_curr = all(isfinite(raw)) ? raw * g_mv_scale : float2(0.0, 0.0);
    float2 v_body = v_sum * rcp(w_sum);
    float spin_diff = length(v_curr - v_body);
    float blend = smoothstep(0.05, 0.45, chaos) * smoothstep(1.5, 4.2, spin_diff);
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
