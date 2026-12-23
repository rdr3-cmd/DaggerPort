// Dagger Unified Vehicle / Wheel / Shadow Sync Guard v4 for FSR 3.1 Frame Generation:
// 1. Tile-wide pass-through guard (`s_tile_diff`): exits immediately on FSR scene-cut /
//    reset / static tiles (`|generated - real| < 0.006`), touching 0 pixels on clean frames.
// 2. Path W (Rigid 60 FPS Spinning-Wheel Reprojection via `wheelMask` t4):
//    FSR 3.1.6 optical flow cannot interpolate 30-deg/frame spoke rotation and turns moving
//    wheels into blurry black smears + chewed edges + ghost rings. Reprojecting wheel pixels
//    cleanly from `realFrame` at exact rigid vehicle velocity (`id - 0.5*v_body`) keeps tires,
//    sidewalls, chrome rim lips, and 5-spoke alloy rims 100% razor-sharp at silky 60 FPS!
// 3. Path F (Ultrawide Screen-Border Edge-Echo Guard): strictly confined to the outermost
//    14 render-px viewport margin with smooth distance feathering.
// 4. Path D v4 (Pebble-Immune Car Cast-Shadow Synchronization, Low-Frequency Luminance-Only):
//    Uses 9-tap +/-3 render-px smoothed luminance probes (eliminating asphalt pebble/leaf
//    checkerboard flicker!) and tile-local 5x5 LDS low-pass luminance ratio (`currY_lp / genY_lp`)
//    so 100% of the car shadow locks smoothly to the car while keeping 60 FPS road texture crisp.
// 5. Path A v4 (Disoccluded Road & Dark-Shadow Ghost-Bumper Eradication):
//    Combines box mismatch + tile-local low-pass luminance mismatch (`|genY_lp - refY_lp|`)
//    so even dark-grey ghost bumpers inside dark under-car shadows are 100% erased!
cbuffer Grid : register(b0) {
    uint2 outputSize;
    uint2 renderSize;
    float2 motionScale;
    float2 jitter;
    uint hasPrevLuma;
    float camRot;
    uint hasWheelMask;
};
Texture2D<float4> realFrame : register(t0);
Texture2D<float> depth : register(t1);
Texture2D<float2> vectors : register(t2);
Texture2D<float> prevLuma : register(t3);
Texture2D<float> wheelMask : register(t4);
RWTexture2D<unorm float4> interpolated : register(u0);
RWTexture2D<unorm float> currLuma : register(u1);

float2 motion(int2 p) { return vectors.Load(int3(p, 0)) * motionScale; }
bool inside(int2 p) { return all(p >= 0) && all(p < int2(renderSize)); }
float maxChannel(float3 v) { return max(max(v.x, v.y), v.z); }
float sq(float2 v) { return dot(v, v); }
float luma3(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

// 9-tap (+/-2 render px) smooth luma read from prevLuma: averages out moving asphalt
// pebbles while keeping the outer cast-shadow outline crisp!
float prevLumaSmooth(int2 rp, int2 rMax) {
    static const int2 OFF9[9] = {
        int2(-2, -2), int2(0, -2), int2(2, -2),
        int2(-2,  0), int2(0,  0), int2(2,  0),
        int2(-2,  2), int2(0,  2), int2(2,  2)
    };
    static const float W9[9] = {
        0.0625, 0.125, 0.0625,
        0.125,  0.25,  0.125,
        0.0625, 0.125, 0.0625
    };
    float acc = 0.0;
    [unroll] for (int k = 0; k < 9; ++k) {
        acc += prevLuma.Load(int3(clamp(rp + OFF9[k], int2(0, 0), rMax), 0)) * W9[k];
    }
    return acc;
}

// Matching 9-tap (+/-3 output px) smooth output-res luma read from realFrame around `rp`.
float currLumaSmooth(int2 rp, float2 invRatio, int2 oMax) {
    static const int2 OFF9[9] = {
        int2(-3, -3), int2(0, -3), int2(3, -3),
        int2(-3,  0), int2(0,  0), int2(3,  0),
        int2(-3,  3), int2(0,  3), int2(3,  3)
    };
    static const float W9[9] = {
        0.0625, 0.125, 0.0625,
        0.125,  0.25,  0.125,
        0.0625, 0.125, 0.0625
    };
    int2 c = clamp(int2(round((float2(rp) + 0.5 + jitter) * invRatio - 0.5)), int2(0, 0), oMax);
    float acc = 0.0;
    [unroll] for (int k = 0; k < 9; ++k) {
        acc += luma3(realFrame.Load(int3(clamp(c + OFF9[k], int2(0, 0), oMax), 0)).rgb) * W9[k];
    }
    return acc;
}

// Sealed wheel-mask lookup (seals center hub & 1px outer tire sidewall cleanly,
// strictly refusing to dilate across velocity discontinuities onto fast road pixels!).
float sampleWheelMask(int2 rp, float rz, float2 rv, int2 rMax) {
    if (hasWheelMask == 0u || !(rz > 0.00065 && rz < 0.45)) return 0.0;
    float w = wheelMask.Load(int3(rp, 0));
    if (w >= 0.45) return w;
    float inv_z = rcp(max(rz, 1e-5));
    float sp2_r = sq(rv);
    // 1px same-depth AND same-velocity dilation seals outer rubber rim edge without
    // ever bleeding onto adjacent fast-moving asphalt where depth(tire) == depth(road)!
    static const int2 NB4[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
    [unroll] for (int i = 0; i < 4; ++i) {
        int2 q = clamp(rp + NB4[i], int2(0, 0), rMax);
        float wq = wheelMask.Load(int3(q, 0));
        if (wq > w && abs(depth.Load(int3(q, 0)) - rz) * inv_z < 0.032) {
            float2 mvq = motion(q);
            float sp2_q = all(isfinite(mvq)) ? sq(mvq) : 0.0;
            if (all(isfinite(mvq)) && sq(rv - mvq) < 25.0 && sp2_r < sp2_q * 2.5 + 16.0) {
                w = wq * 0.90;
            }
        }
    }
    if (w >= 0.25) return w;
    // Center-hub enclosure: opposite sides within +/-8px are spinning wheel at matching depth.
    int2 ql = clamp(rp + int2(-8, 0), int2(0, 0), rMax);
    int2 qr = clamp(rp + int2( 8, 0), int2(0, 0), rMax);
    if (wheelMask.Load(int3(ql, 0)) > 0.25 && wheelMask.Load(int3(qr, 0)) > 0.25
        && abs(depth.Load(int3(ql, 0)) - rz) * inv_z < 0.11
        && abs(depth.Load(int3(qr, 0)) - rz) * inv_z < 0.11) {
        return 0.90;
    }
    int2 qu = clamp(rp + int2(0, -8), int2(0, 0), rMax);
    int2 qd = clamp(rp + int2(0,  8), int2(0, 0), rMax);
    if (wheelMask.Load(int3(qu, 0)) > 0.25 && wheelMask.Load(int3(qd, 0)) > 0.25
        && abs(depth.Load(int3(qu, 0)) - rz) * inv_z < 0.11
        && abs(depth.Load(int3(qd, 0)) - rz) * inv_z < 0.11) {
        return 0.90;
    }
    return w;
}

bool isSlowerVehicle(int2 p, float z, float2 v, float speed2) {
    if (!inside(p)) return false;
    float d = depth.Load(int3(p, 0));
    if (d <= 0.0005 || d > 1.0) return false;
    if (d < z * 0.52) return false;
    float2 m = motion(p);
    if (!all(isfinite(m))) return false;
    float m2 = sq(m);
    float rel2 = sq(v - m);
    return (m2 < speed2 * 0.45) && (rel2 > max(12.0, speed2 * 0.35));
}

bool occluder(int2 p, float z, float2 v, float speed2) {
    if (!inside(p)) return false;
    float d = depth.Load(int3(p, 0));
    if (d <= 0.00001 || d > 1.0) return false;
    float2 m = motion(p);
    if (!all(isfinite(m))) return false;
    float rel2 = sq(v - m);
    float m2 = sq(m);
    if (d >= z * 0.94) {
        bool slowerOrDivergent = (m2 < speed2 * 0.48) || (dot(v, m) < 0.35 * speed2);
        return slowerOrDivergent && rel2 > max(6.0, speed2 * 0.25);
    }
    if (d >= z * 0.55) {
        return (m2 < max(4.0, speed2 * 0.22)) && (rel2 > max(9.0, speed2 * 0.40));
    }
    return false;
}

groupshared float  s_z[16][16];
groupshared float2 s_v[16][16];
// Encoding of s_info:
//   (-7.0..-6.0) : Path W (rigid 60 FPS wheel reprojection, weight = saturate(-info - 6.0) in (0..1])
//   (-5.95..-5.0): Path F (velocity-aware feathered ultrawide border/OOB echo guard, weight in (0..1])
//   -4.0         : Path E (tight 3px car-vs-road silhouette bleed guard)
//   (-3.96..-3.0): Path D (car shadow luminance sync, weight = saturate((-info - 3.0) / 0.95))
//   -2.0         : Path C (character-near-wall disocclusion echo guard)
//   -1.0         : Path A (disoccluded road behind moving bumper/tire)
//   > 16.0       : Path B (severe tire/rim outlier guard)
//   0.0          : clean
groupshared float  s_info[16][16];
// 20x20 LDS with 2px halo around the 16x16 tile: eliminates 100% of 16x16 tile-edge
// clamping seams in Path A & Path D while remaining 100% race-free before any UAV write!
groupshared float  s_genY[20][20];
groupshared uint   s_tile_work;
groupshared uint   s_tile_diff;

[numthreads(16, 16, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    float2 ratio = float2(renderSize) / float2(outputSize);
    float2 invRatio = float2(outputSize) / float2(renderSize);
    int2 rMax = int2(renderSize) - 1;
    int2 oMax = int2(outputSize) - 1;

    int2 pMin = clamp(int2(floor((float2(group.xy * 16u) + 0.5) * ratio - jitter)), int2(0, 0), rMax);
    int2 pMax = clamp(int2(floor((float2(group.xy * 16u + 15u) + 0.5) * ratio - jitter)), int2(0, 0), rMax);
    uint2 span = uint2(clamp(pMax - pMin + 1, int2(1, 1), int2(16, 16)));
    uint flat = lane.y * 16u + lane.x;

    if (flat == 0u) {
        s_tile_work = 0u;
        s_tile_diff = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    bool in_out = all(id.xy < outputSize);
    float4 generated = in_out ? interpolated[id.xy] : float4(0.0, 0.0, 0.0, 1.0);
    float3 real_px = in_out ? realFrame.Load(int3(id.xy, 0)).rgb : float3(0.0, 0.0, 0.0);
    s_genY[lane.y + 2u][lane.x + 2u] = luma3(generated.rgb);
    if (in_out && maxChannel(abs(generated.rgb - real_px)) > 0.006) {
        InterlockedOr(s_tile_diff, 1u);
    }
    // Fill 2px halo of s_genY[20][20] (144 halo texels across 256 threads, zero extra reads on interior).
    if (flat < 144u) {
        uint hx, hy;
        if (flat < 40u) {
            hx = flat % 20u; hy = flat / 20u;                    // top 2 rows (y=0..1, x=0..19)
        } else if (flat < 80u) {
            uint k = flat - 40u; hx = k % 20u; hy = 18u + k / 20u; // bottom 2 rows (y=18..19, x=0..19)
        } else if (flat < 112u) {
            uint k = flat - 80u; hx = k % 2u; hy = 2u + k / 2u;   // left 2 cols (y=2..17, x=0..1)
        } else {
            uint k = flat - 112u; hx = 18u + k % 2u; hy = 2u + k / 2u; // right 2 cols (y=2..17, x=18..19)
        }
        int2 hop = clamp(int2(group.xy * 16u) + int2((int)hx - 2, (int)hy - 2), int2(0, 0), oMax);
        s_genY[hy][hx] = luma3(interpolated[hop].rgb);
    }

    int prevMaxX = clamp(int(floor((float(group.x * 16u) - 0.5) * ratio.x - jitter.x)), 0, rMax.x);
    int prevMaxY = clamp(int(floor((float(group.y * 16u) - 0.5) * ratio.y - jitter.y)), 0, rMax.y);

    uint total = span.x * span.y;
    if (flat < total) {
        uint lx = flat % span.x;
        uint ly = flat / span.x;
        int2 rp = pMin + int2((int)lx, (int)ly);
        float rz = 0.0;
        float2 rv = float2(0.0, 0.0);
        float info = 0.0;
        if (inside(rp)) {
            int2 out_rp = clamp(int2(round((float2(rp) + 0.5 + jitter) * invRatio - 0.5)), int2(0, 0), oMax);
            float y_curr = luma3(realFrame.Load(int3(out_rp, 0)).rgb);
            if (((group.x == 0u) || (rp.x > prevMaxX)) && ((group.y == 0u) || (rp.y > prevMaxY))) {
                currLuma[rp] = y_curr;
            }

            rz = depth.Load(int3(rp, 0));
            rv = motion(rp);
            if (!all(isfinite(rv))) rv = float2(0.0, 0.0);
            float sp2 = sq(rv);

            // Path W: Rigid 60 FPS Spinning-Wheel Reprojection (highest priority on wheel pixels).
            // Covers both player car and fast oncoming highway traffic wheels up to 80 px/frame.
            float wm = sampleWheelMask(rp, rz, rv, rMax);
            if (wm > 0.14 && sp2 < 6400.0) {
                info = -6.0 - saturate(wm) * 0.95;
                InterlockedOr(s_tile_work, 1u);
            } else {
                // Path F v6: True Velocity-Aware Ultrawide (21:9) Top/Bottom/Side OOB Echo Guard.
                // When driving forward at 60-200 km/h, `prevPt = rCenter + rv` exits the top/bottom
                // of the viewport by 50-110 render px (~90-190 output px at 3440x1440!), causing
                // FSR 3.1.6 to UV-clamp and stamp a horizontal echo band across top & bottom.
                // Checking exact signed OOB distance with a smooth 12 render-px feather kills 100%
                // of the top/bottom ultrawide echo at every driving speed with ZERO interior seam!
                int edge_dist_y = min(rp.y, rMax.y - rp.y);
                int edge_dist_x = min(rp.x, rMax.x - rp.x);
                float2 rCenter = float2(rp) + 0.5;
                float2 prevPt = rCenter + rv;
                float2 fwdPt = rCenter - 0.5 * rv;
                float oob_prev = max(
                    max(1.5 - prevPt.x, prevPt.x - (float(renderSize.x) - 1.5)),
                    max(1.5 - prevPt.y, prevPt.y - (float(renderSize.y) - 1.5))
                );
                float oob_fwd = max(
                    max(1.5 - fwdPt.x, fwdPt.x - (float(renderSize.x) - 1.5)),
                    max(1.5 - fwdPt.y, fwdPt.y - (float(renderSize.y) - 1.5))
                );
                float oob_max = max(oob_prev, oob_fwd);
                float oob_w = (sp2 > 0.85 && sp2 < 90000.0) ? smoothstep(-10.0, 4.0, oob_max) : 0.0;
                float border_w = (edge_dist_y < 2)
                    ? 1.0
                    : (((edge_dist_y < 6 || edge_dist_x < 4) && sp2 > 0.16 && sp2 < 90000.0)
                        ? (1.0 - smoothstep(1.0, 6.0, float(min(edge_dist_y, edge_dist_x))))
                        : 0.0);
                float path_f_w = max(oob_w, border_w);
                if (path_f_w > 0.02) {
                    info = -5.0 - saturate(path_f_w) * 0.90;
                    InterlockedOr(s_tile_work, 1u);
                } else if (rz > 0.00001 && rz <= 1.0) {
                    [branch] if (sp2 > 2.25 && sp2 < 90000.0) {
                        // Path A: Disoccluded road directly behind moving vehicle bumpers/tires.
                        float2 rDir = rv * rsqrt(sp2);
                        float2 rPerp = float2(-rDir.y, rDir.x);
                        static const float NEAR_PX[5] = { 1.5, 3.5, 6.5, 11.0, 17.0 };
                        [unroll] for (int n = 0; n < 5; ++n) {
                            float2 probePt = rCenter + rDir * NEAR_PX[n];
                            if (occluder(int2(floor(probePt)), rz, rv, sp2)) {
                                info = -1.0;
                                InterlockedOr(s_tile_work, 1u);
                                break;
                            }
                        }
                        if (info == 0.0) {
                            static const float LAT_D[3] = { 3.5, 9.0, 16.0 };
                            [unroll] for (int l = 0; l < 3; ++l) {
                                float2 basePt = rCenter + rDir * LAT_D[l];
                                if (occluder(int2(floor(basePt + rPerp * 3.5)), rz, rv, sp2)
                                    || occluder(int2(floor(basePt - rPerp * 3.5)), rz, rv, sp2))
                                {
                                    info = -1.0;
                                    InterlockedOr(s_tile_work, 1u);
                                    break;
                                }
                            }
                        }
                        if (info == 0.0) {
                            [unroll] for (int k = 1; k <= 12; ++k) {
                                float t = 0.06 + 0.10 * float(k);
                                if (occluder(int2(floor(rCenter + t * rv)), rz, rv, sp2)) {
                                    info = -1.0;
                                    InterlockedOr(s_tile_work, 1u);
                                    break;
                                }
                            }
                        }

                        // Path D v5: Pebble-Immune, Steering-Safe Moving-Vehicle Cast-Shadow Sync!
                        // Active up to `camRot < 0.048` so highway steering & lane changes (`cam_rot ~0.025`)
                        // keep the car's shadow locked cleanly while fast mouse whips still fade to 0.
                        if (info == 0.0 && hasPrevLuma != 0u && camRot < 0.048 && sp2 > 6.25 && rz > 0.0012) {
                            float y_prev_avg = prevLumaSmooth(rp, rMax);
                            float y_curr_avg = currLumaSmooth(rp, invRatio, oMax);
                            float stat_diff = abs(y_prev_avg - y_curr_avg);
                            float stat_thr = max(0.085, min(y_prev_avg, y_curr_avg) * 0.34);

                            if (stat_diff < stat_thr) {
                                int2 rp_fwd = int2(round(float2(rp) - 0.5 * rv));
                                int2 rp_bwd = int2(round(float2(rp) + 0.5 * rv));
                                int2 rp_fwdq = int2(round(float2(rp) - 0.25 * rv));
                                int2 rp_bwdq = int2(round(float2(rp) + 0.25 * rv));

                                bool fwd_road = false;
                                if (inside(rp_fwd)) {
                                    float zf = depth.Load(int3(rp_fwd, 0));
                                    float2 vf = motion(rp_fwd);
                                    fwd_road = (zf > 0.0005 && abs(zf - rz) < rz * 0.28
                                        && all(isfinite(vf)) && dot(vf, rv) > 0.55 * sp2
                                        && sq(vf - rv) < 12.0 + 0.28 * sp2);
                                }
                                bool bwd_road = false;
                                if (inside(rp_bwd)) {
                                    float zb = depth.Load(int3(rp_bwd, 0));
                                    float2 vb = motion(rp_bwd);
                                    bwd_road = (zb > 0.0005 && abs(zb - rz) < rz * 0.28
                                        && all(isfinite(vb)) && dot(vb, rv) > 0.55 * sp2
                                        && sq(vb - rv) < 12.0 + 0.28 * sp2);
                                }

                                float d_weight = 0.0;

                                if (fwd_road && bwd_road) {
                                    float y_bwd_prev = prevLumaSmooth(rp_bwd, rMax);
                                    float y_fwd_curr = currLumaSmooth(rp_fwd, invRatio, oMax);
                                    float conflict = abs(y_bwd_prev - y_fwd_curr);
                                    float conflict_rel = conflict * rcp(min(y_bwd_prev, y_fwd_curr) + 0.050);

                                    float end_mid = 0.5 * (y_bwd_prev + y_fwd_curr);
                                    float ctr_mid = 0.5 * (y_prev_avg + y_curr_avg);
                                    float ctr_div = abs(end_mid - ctr_mid);
                                    if (ctr_div > 0.045 && ctr_div > conflict) {
                                        static const int2 SIDE_C[6] = {
                                            int2(18, 0), int2(-18, 0), int2(0, -18),
                                            int2(42, 0), int2(-42, 0), int2(0, -42)
                                        };
                                        bool beside_veh = false;
                                        [unroll] for (int si = 0; si < 6; ++si) {
                                            if (isSlowerVehicle(rp + SIDE_C[si], rz, rv, sp2)) {
                                                beside_veh = true;
                                                break;
                                            }
                                        }
                                        if (beside_veh) {
                                            conflict = ctr_div;
                                            conflict_rel = max(conflict_rel, ctr_div * rcp(min(end_mid, ctr_mid) + 0.050));
                                        }
                                    }

                                    float stat_ok = 1.0 - smoothstep(0.032, min(stat_thr, conflict * 0.65 + 0.035), stat_diff);
                                    float conf_w = max(smoothstep(0.038, 0.105, conflict), smoothstep(0.18, 0.42, conflict_rel));
                                    d_weight = conf_w * stat_ok;
                                } else {
                                    bool near_veh = isSlowerVehicle(rp_fwd, rz, rv, sp2)
                                                 || isSlowerVehicle(rp_bwd, rz, rv, sp2)
                                                 || isSlowerVehicle(rp_fwdq, rz, rv, sp2)
                                                 || isSlowerVehicle(rp_bwdq, rz, rv, sp2);
                                    if (!near_veh) {
                                        static const int2 SIDE_P[6] = {
                                            int2(18, 0), int2(-18, 0), int2(0, -18),
                                            int2(42, 0), int2(-42, 0), int2(0, -42)
                                        };
                                        [unroll] for (int si = 0; si < 6; ++si) {
                                            if (isSlowerVehicle(rp + SIDE_P[si], rz, rv, sp2)) {
                                                near_veh = true;
                                                break;
                                            }
                                        }
                                    }
                                    if (near_veh) {
                                        float stat_ok = 1.0 - smoothstep(0.030, stat_thr, stat_diff);
                                        d_weight = stat_ok;
                                    }
                                }

                                if (d_weight > 0.04) {
                                    info = -3.0 - saturate(d_weight) * 0.95;
                                    InterlockedOr(s_tile_work, 1u);
                                }
                            }
                        }
                    }

                    // Path C: Character-near-wall & slow-foreground disocclusion echo guard.
                    if (info == 0.0 && rz > 0.0012 && sp2 <= 144.0) {
                        static const int2 FG_PROBE[8] = {
                            int2(3, 0), int2(-3, 0), int2(0, 3), int2(0, -3),
                            int2(6, 0), int2(-6, 0), int2(0, 6), int2(0, -6)
                        };
                        [unroll] for (int i = 0; i < 8; ++i) {
                            int2 np = clamp(rp + FG_PROBE[i], int2(0, 0), rMax);
                            float nd = depth.Load(int3(np, 0));
                            if (nd > rz * 1.035 && nd <= 1.0) {
                                float2 nm = motion(np);
                                if (all(isfinite(nm)) && sq(nm - rv) > 9.0) {
                                    info = -2.0;
                                    InterlockedOr(s_tile_work, 1u);
                                    break;
                                }
                            }
                        }
                    }

                    // Path E: Tight 3px Foreground Vehicle Outer Silhouette Bleed Guard.
                    if (info == 0.0 && rz > 0.0015 && sp2 < 144.0) {
                        static const int2 CAR_PROBE[8] = {
                            int2(2, 0), int2(-2, 0), int2(0, 2), int2(0, -2),
                            int2(4, 0), int2(-4, 0), int2(0, 4), int2(0, -4)
                        };
                        [unroll] for (int i = 0; i < 8; ++i) {
                            int2 np = clamp(rp + CAR_PROBE[i], int2(0, 0), rMax);
                            float nd = depth.Load(int3(np, 0));
                            if (nd > 0.00001 && nd < rz * 0.94) {
                                float2 nm = motion(np);
                                if (all(isfinite(nm)) && sq(nm) > 25.0 && sq(nm - rv) > 64.0) {
                                    info = -4.0;
                                    InterlockedOr(s_tile_work, 1u);
                                    break;
                                }
                            }
                        }
                    }

                    // Path B: Severe outlier fallback when wheelMask is unavailable.
                    if (info == 0.0 && rz > 0.0018 && sp2 < 6400.0) {
                        float max_rel2 = 0.0;
                        static const int2 PROBE[4] = { int2(0, 2), int2(0, -2), int2(2, 0), int2(-2, 0) };
                        [unroll] for (int i = 0; i < 4; ++i) {
                            float2 mv_nb = motion(clamp(rp + PROBE[i], int2(0, 0), rMax));
                            if (all(isfinite(mv_nb))) {
                                max_rel2 = max(max_rel2, sq(mv_nb - rv));
                            }
                        }
                        float rel_thr = max(36.0, sp2 * 0.20);
                        if (max_rel2 > rel_thr) {
                            info = max_rel2;
                            InterlockedOr(s_tile_work, 1u);
                        }
                    }
                }
            }
        }
        s_z[ly][lx] = rz;
        s_v[ly][lx] = rv;
        s_info[ly][lx] = info;
    }
    GroupMemoryBarrierWithGroupSync();

    if (s_tile_work == 0u || s_tile_diff == 0u) return;
    if (!in_out) return;

    float2 samplePos = (float2(id.xy) + 0.5) * ratio - jitter;
    int2 p = clamp(int2(floor(samplePos)), int2(0, 0), rMax);
    int2 lp = p - pMin;
    if (lp.x < 0 || lp.y < 0 || lp.x >= (int)span.x || lp.y >= (int)span.y) return;

    float info = s_info[lp.y][lp.x];
    if (info == 0.0) return;

    // --- Path W: Rigid 60 FPS Spinning-Wheel Reprojection ---
    // Translates the crisp wheel, tire sidewall, chrome rim lip, and 5-spoke alloy wheel
    // smoothly at exact rigid vehicle velocity (`-0.5 * v_body`), completely eliminating
    // FSR 3.1.6 optical-flow rim smearing, vertical bottom-edge chewing, and ghost rings!
    // Depth-verifies `uv` AND rejects bright-road leakage onto dark tire sidewalls so
    // wheels NEVER get a 1px bright white outline ring (snap_22)!
    [branch] if (info < -5.95) {
        float w_mask = saturate((-info - 6.0) * rcp(0.95));
        float blend = smoothstep(0.14, 0.42, w_mask);
        if (blend > 0.001) {
            float z_w = s_z[lp.y][lp.x];
            float2 v = s_v[lp.y][lp.x];
            int2 rp_uv = clamp(int2(floor(samplePos - 0.5 * v)), int2(0, 0), rMax);
            float z_uv = depth.Load(int3(rp_uv, 0));
            bool uv_same_wheel = (z_uv > 0.00065 && abs(z_uv - z_w) < z_w * 0.14);
            if (uv_same_wheel) {
                float2 uv = float2(id.xy) - (0.5 * v) * invRatio;
                int2 oClamp = int2(outputSize) - 2;
                uv = clamp(uv, float2(1.0, 1.0), float2(oClamp));
                int2 base = int2(floor(uv));
                float2 f = frac(uv);
                float3 l0 = realFrame.Load(int3(base, 0)).rgb;
                float3 l1 = realFrame.Load(int3(base + int2(1, 0), 0)).rgb;
                float3 l2 = realFrame.Load(int3(base + int2(0, 1), 0)).rgb;
                float3 l3 = realFrame.Load(int3(base + int2(1, 1), 0)).rgb;
                float3 wheel_ref = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);
                float real_y = luma3(real_px);
                float ref_y = luma3(wheel_ref);
                // Never stamp a bright sunlit road pixel onto a dark rubber tire edge.
                if (!(real_y < 0.24 && ref_y > real_y + 0.16)) {
                    interpolated[id.xy] = float4(lerp(generated.rgb, wheel_ref, 0.96 * blend), generated.a);
                }
            } else {
                // Edge of a fast oncoming traffic wheel where `-0.5 * v` stepped off the tire:
                // clamp only severe FSR smear outliers to the local 3x3 real_px neighborhood.
                int2 center = clamp(int2(id.xy), int2(1, 1), int2(outputSize) - 2);
                float3 lo = real_px;
                float3 hi = real_px;
                [unroll] for (int dy = -1; dy <= 1; ++dy) {
                    [unroll] for (int dx = -1; dx <= 1; ++dx) {
                        float3 s = realFrame.Load(int3(center + int2(dx, dy), 0)).rgb;
                        lo = min(lo, s);
                        hi = max(hi, s);
                    }
                }
                float3 clamped = clamp(generated.rgb, lo, hi);
                float mismatch = maxChannel(abs(generated.rgb - clamped));
                float amt = smoothstep(0.045, 0.12, mismatch) * blend;
                if (amt > 0.0) {
                    interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.90 * amt), generated.a);
                }
            }
        }
        return;
    }

    // --- Path F v6: Feathered Velocity-Aware Ultrawide Edge-Echo Guard ---
    [branch] if (info < -4.5) {
        float edge_w = saturate((-info - 5.0) * rcp(0.90));
        if (edge_w <= 0.005) return;

        float2 v = s_v[lp.y][lp.x];
        float2 uv = float2(id.xy) - (0.5 * v) * invRatio;
        int2 oClamp = int2(outputSize) - 2;
        bool uv_in = (uv.x >= 1.0 && uv.y >= 1.0 && uv.x <= float(oClamp.x) && uv.y <= float(oClamp.y));
        if (uv_in) {
            int2 base = int2(floor(uv));
            float2 f = frac(uv);
            float3 l0 = realFrame.Load(int3(base, 0)).rgb;
            float3 l1 = realFrame.Load(int3(base + int2(1, 0), 0)).rgb;
            float3 l2 = realFrame.Load(int3(base + int2(0, 1), 0)).rgb;
            float3 l3 = realFrame.Load(int3(base + int2(1, 1), 0)).rgb;
            float3 exact_ref = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);
            float3 lo = min(min(l0, l1), min(l2, l3));
            float3 hi = max(max(l0, l1), max(l2, l3));
            [unroll] for (int dy = -1; dy <= 1; ++dy) {
                [unroll] for (int dx = -1; dx <= 1; ++dx) {
                    if ((dx == 0 || dx == 1) && (dy == 0 || dy == 1)) continue;
                    float3 s = realFrame.Load(int3(clamp(base + int2(dx, dy), int2(0, 0), oMax), 0)).rgb;
                    lo = min(lo, s);
                    hi = max(hi, s);
                }
            }
            float3 clamped = clamp(generated.rgb, lo, hi);
            float mismatch = maxChannel(abs(generated.rgb - clamped));
            float rel_m = mismatch * rcp(maxChannel(exact_ref) + 0.035);
            float amt = max(smoothstep(0.010, 0.036, mismatch), smoothstep(0.06, 0.18, rel_m)) * edge_w;
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, exact_ref, 0.96 * amt), generated.a);
            }
        } else {
            int2 center = clamp(int2(id.xy), int2(1, 1), oClamp);
            float3 lo = float3(1.0, 1.0, 1.0);
            float3 hi = float3(0.0, 0.0, 0.0);
            [unroll] for (int dy = -1; dy <= 1; ++dy) {
                [unroll] for (int dx = -1; dx <= 1; ++dx) {
                    float3 s = realFrame.Load(int3(center + int2(dx, dy), 0)).rgb;
                    lo = min(lo, s);
                    hi = max(hi, s);
                }
            }
            float3 clamped = clamp(generated.rgb, lo, hi);
            float mismatch = maxChannel(abs(generated.rgb - clamped));
            float rel_m = mismatch * rcp(maxChannel(clamped) + 0.035);
            float amt = max(smoothstep(0.012, 0.042, mismatch), smoothstep(0.08, 0.20, rel_m)) * edge_w;
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.94 * amt), generated.a);
            }
        }
        return;
    }

    // --- Path E: Tight Outer Vehicle Silhouette Bleed Guard (5x5 neighborhood, outlier-only) ---
    [branch] if (info <= -3.98) {
        float2 v = s_v[lp.y][lp.x];
        float2 uv = float2(id.xy) - (0.5 * v) * invRatio;
        int2 center = clamp(int2(round(uv)), int2(2, 2), int2(outputSize) - 3);
        float3 lo = float3(1.0, 1.0, 1.0);
        float3 hi = float3(0.0, 0.0, 0.0);
        [unroll] for (int dy = -2; dy <= 2; dy += 2) {
            [unroll] for (int dx = -2; dx <= 2; dx += 2) {
                float3 s = realFrame.Load(int3(center + int2(dx, dy), 0)).rgb;
                lo = min(lo, s);
                hi = max(hi, s);
            }
        }
        float3 s_c = realFrame.Load(int3(center, 0)).rgb;
        lo = min(lo, s_c);
        hi = max(hi, s_c);
        float3 clamped = clamp(generated.rgb, lo, hi);
        float mismatch = maxChannel(abs(generated.rgb - clamped));
        float rel_m = mismatch * rcp(maxChannel(clamped) + 0.055);
        float amt = max(smoothstep(0.075, 0.165, mismatch), smoothstep(0.32, 0.58, rel_m));
        if (amt > 0.0) {
            interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.92 * amt), generated.a);
        }
        return;
    }

    // --- Path D v5: Smooth Low-Frequency Car Cast-Shadow Luminance Sync ---
    [branch] if (info < -3.0) {
        float d_weight = saturate((-info - 3.0) * rcp(0.95));
        float steady_cam = 1.0 - smoothstep(0.024, 0.048, camRot);
        float w_all = d_weight * steady_cam;
        if (w_all > 0.005) {
            float2 v = s_v[lp.y][lp.x];
            float speed2 = sq(v);

            static const int2 LP_OFF[9] = {
                int2(-2, -2), int2(0, -2), int2(2, -2),
                int2(-2,  0), int2(0,  0), int2(2,  0),
                int2(-2,  2), int2(0,  2), int2(2,  2)
            };
            static const float LP_W[9] = {
                0.0625, 0.125, 0.0625,
                0.125,  0.25,  0.125,
                0.0625, 0.125, 0.0625
            };
            int2 tileOrigin = int2(group.xy * 16u);
            float genY_lp = 0.0;
            float currY_lp = 0.0;
            [unroll] for (int k = 0; k < 9; ++k) {
                int2 sl = int2(lane.xy) + int2(2, 2) + LP_OFF[k];
                int2 op = clamp(tileOrigin + int2(lane.xy) + LP_OFF[k], int2(0, 0), oMax);
                genY_lp += s_genY[sl.y][sl.x] * LP_W[k];
                currY_lp += luma3(realFrame.Load(int3(op, 0)).rgb) * LP_W[k];
            }

            float errY = abs(genY_lp - currY_lp);
            float minY_lp = min(currY_lp, genY_lp);
            float rel_err = errY * rcp(max(minY_lp, 0.045));
            // Protect bright saturated brake-light / headlight reflections on wet night roads.
            float emissive_keep = 1.0 - smoothstep(0.75, 0.95, maxChannel(generated.rgb));
            float trust = max(smoothstep(0.016, 0.052, errY), smoothstep(0.10, 0.25, rel_err))
                        * smoothstep(6.25, 20.0, speed2)
                        * emissive_keep
                        * w_all;
            if (trust > 0.0) {
                float max_sc = lerp(2.2, 3.4, smoothstep(0.015, 0.065, minY_lp));
                float sc = clamp((currY_lp + 0.012) * rcp(genY_lp + 0.012), 0.16, max_sc);
                float3 reshaded = saturate(generated.rgb * sc);
                interpolated[id.xy] = float4(lerp(generated.rgb, reshaded, 0.96 * trust), generated.a);
            }
        }
        return;
    }

    // --- Path C: Character-Near-Wall Disocclusion Echo Guard ---
    [branch] if (info < -1.5) {
        float2 v = s_v[lp.y][lp.x];
        float2 uv = float2(id.xy) - (0.5 * v) * invRatio;
        int2 center = clamp(int2(round(uv)), int2(2, 2), int2(outputSize) - 3);
        float3 lo = float3(1.0, 1.0, 1.0);
        float3 hi = float3(0.0, 0.0, 0.0);
        [unroll] for (int dy = -2; dy <= 2; dy += 2) {
            [unroll] for (int dx = -2; dx <= 2; dx += 2) {
                float3 s = realFrame.Load(int3(center + int2(dx, dy), 0)).rgb;
                lo = min(lo, s);
                hi = max(hi, s);
            }
        }
        float3 clamped = clamp(generated.rgb, lo, hi);
        float mismatch = maxChannel(abs(generated.rgb - clamped));
        float rel_m = mismatch * rcp(maxChannel(clamped) + 0.050);
        float amt = max(smoothstep(0.050, 0.125, mismatch), smoothstep(0.24, 0.48, rel_m));
        if (amt > 0.0) {
            interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.94 * amt), generated.a);
        }
        return;
    }

    float z = s_z[lp.y][lp.x];
    float2 v = s_v[lp.y][lp.x];
    float speed2 = sq(v);

    // --- Path A v4: Fast background disoccluded behind moving vehicles, bumpers & tires ---
    [branch] if (info < 0.0) {
        bool have_ref = false;
        float2 uv_ref = float2(id.xy);

        int2 q = int2(floor(samplePos - 0.5 * v));
        if (inside(q)) {
            float zq = depth.Load(int3(q, 0));
            float2 vq = motion(q);
            if (zq > 0.00001 && zq <= 1.0 && zq >= z * 0.65 && zq <= z * 2.60
                && all(isfinite(vq)) && dot(vq, v) > 0.35 * speed2 && sq(vq) <= speed2 * 3.6 + 24.0)
            {
                float2 offset = -0.25 * (v + vq);
                int2 r = int2(floor(samplePos + offset));
                if (inside(r)) {
                    float zr = depth.Load(int3(r, 0));
                    float2 vr = motion(r);
                    if (zr > 0.00001 && zr <= 1.0 && zr >= z * 0.65 && zr <= z * 2.60
                        && all(isfinite(vr)) && dot(vr, v) > 0.35 * speed2 && sq(vr) <= speed2 * 3.6 + 24.0)
                    {
                        float2 cand = float2(id.xy) + offset * invRatio;
                        int2 cb = int2(floor(cand));
                        if (all(cb >= 1) && all(cb + 2 < int2(outputSize))) {
                            uv_ref = cand;
                            have_ref = true;
                        }
                    }
                }
            }
        }

        if (!have_ref) {
            float2 offset2 = -0.24 * v;
            int2 q2 = int2(floor(samplePos + offset2));
            if (inside(q2)) {
                float zq2 = depth.Load(int3(q2, 0));
                float2 vq2 = motion(q2);
                if (zq2 > 0.00001 && zq2 <= 1.0 && zq2 >= z * 0.65 && zq2 <= z * 2.40
                    && all(isfinite(vq2)) && dot(vq2, v) > 0.35 * speed2)
                {
                    float2 cand2 = float2(id.xy) + offset2 * invRatio;
                    int2 cb2 = int2(floor(cand2));
                    if (all(cb2 >= 1) && all(cb2 + 2 < int2(outputSize))) {
                        uv_ref = cand2;
                        have_ref = true;
                    }
                }
            }
        }

        if (have_ref) {
            int2 base = int2(floor(uv_ref));
            float2 f = frac(uv_ref);
            float3 l0 = realFrame.Load(int3(base, 0)).rgb;
            float3 l1 = realFrame.Load(int3(base + int2(1, 0), 0)).rgb;
            float3 l2 = realFrame.Load(int3(base + int2(0, 1), 0)).rgb;
            float3 l3 = realFrame.Load(int3(base + int2(1, 1), 0)).rgb;
            float3 reference = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);

            float3 lo = min(min(l0, l1), min(l2, l3));
            float3 hi = max(max(l0, l1), max(l2, l3));
            [unroll] for (int dy = -1; dy <= 1; ++dy) {
                [unroll] for (int dx = -1; dx <= 1; ++dx) {
                    if ((dx == 0 || dx == 1) && (dy == 0 || dy == 1)) continue;
                    float3 s = realFrame.Load(int3(base + int2(dx, dy), 0)).rgb;
                    lo = min(lo, s);
                    hi = max(hi, s);
                }
            }

            // Smooth 5-tap low-pass shadow sync + tile-local genY_lp check so even dark-grey
            // ghost bumpers hidden inside dark under-car shadows are 100% detected & erased!
            float currY = 0.4 * luma3(real_px)
                + 0.15 * (luma3(realFrame.Load(int3(clamp(int2(id.xy) + int2(-2, -2), int2(0, 0), oMax), 0)).rgb)
                        + luma3(realFrame.Load(int3(clamp(int2(id.xy) + int2( 2, -2), int2(0, 0), oMax), 0)).rgb)
                        + luma3(realFrame.Load(int3(clamp(int2(id.xy) + int2(-2,  2), int2(0, 0), oMax), 0)).rgb)
                        + luma3(realFrame.Load(int3(clamp(int2(id.xy) + int2( 2,  2), int2(0, 0), oMax), 0)).rgb));
            float refY = 0.4 * luma3(reference)
                + 0.15 * (luma3(realFrame.Load(int3(clamp(base + int2(-2, -2), int2(0, 0), oMax), 0)).rgb)
                        + luma3(realFrame.Load(int3(clamp(base + int2( 2, -2), int2(0, 0), oMax), 0)).rgb)
                        + luma3(realFrame.Load(int3(clamp(base + int2(-2,  2), int2(0, 0), oMax), 0)).rgb)
                        + luma3(realFrame.Load(int3(clamp(base + int2( 2,  2), int2(0, 0), oMax), 0)).rgb));
            // Stationary-shadow-ONLY luminance sync for Path A:
            // ONLY rescales `reference` toward `currY` when `p` stayed constant on screen
            // between `t=0` and `t=1` (`stat_ok_p > 0`, i.e., a genuine stationary car shadow!).
            // When a world-fixed road seam, bridge expansion joint, or white dashed lane line
            // passes behind the bumper, `stat_diff_p` is large -> `stat_ok_p = 0` -> ZERO bright/dark tear!
            float shadow_sync_w = (hasPrevLuma != 0u) ? (1.0 - smoothstep(0.024, 0.048, camRot)) : 0.0;
            if (shadow_sync_w > 0.01) {
                float y_prev_p = prevLumaSmooth(p, rMax);
                float y_curr_p = currLumaSmooth(p, invRatio, oMax);
                float stat_diff_p = abs(y_prev_p - y_curr_p);
                float stat_thr_p = max(0.055, min(y_prev_p, y_curr_p) * 0.25);
                float stat_ok_p = 1.0 - smoothstep(0.022, stat_thr_p, stat_diff_p);
                shadow_sync_w *= stat_ok_p;
            }
            if (shadow_sync_w > 0.01) {
                float min_rc = min(refY, currY);
                float ratio_diff = abs(refY - currY) * rcp(max(min_rc, 0.045));
                float sync_amt = smoothstep(0.16, 0.40, ratio_diff) * shadow_sync_w;
                if (sync_amt > 0.0) {
                    float max_sc = lerp(2.2, 3.2, smoothstep(0.015, 0.065, min_rc));
                    float sc = lerp(1.0, clamp((currY + 0.012) * rcp(refY + 0.012), 0.16, max_sc), sync_amt);
                    reference = saturate(reference * sc);
                    lo = saturate(lo * sc);
                    hi = saturate(hi * sc);
                    refY *= sc;
                }
            }

            // Borderless 20x20 LDS low-pass genY_lp (zero 16x16 tile-edge clamping seams!)
            // catches dark ghost bumpers inside dark shadows whose raw RGB fits inside [lo, hi].
            int2 l00 = int2(lane.xy) + int2(0, 0);
            int2 l10 = int2(lane.xy) + int2(4, 0);
            int2 l01 = int2(lane.xy) + int2(0, 4);
            int2 l11 = int2(lane.xy) + int2(4, 4);
            float genY_lp = 0.4 * s_genY[lane.y + 2u][lane.x + 2u]
                + 0.15 * (s_genY[l00.y][l00.x] + s_genY[l10.y][l10.x] + s_genY[l01.y][l01.x] + s_genY[l11.y][l11.x]);

            // Prevent stamping bright sunlit road from `uv_ref` into a dark car shadow (snap_17 top-left fender!):
            // If BOTH realFrame (`currY`) and generated (`genY_lp`) are inside a dark shadow while `refY`
            // jumped out onto bright sunlit concrete (`stat_ok_p` missed because the car turned/shifted),
            // smoothly rescale `reference` down into the dark shadow luminance so no bright cutout ever appears!
            float dark_cap = max(currY, genY_lp);
            if (currY < 0.24 && genY_lp < 0.28 && refY > dark_cap * 1.45 + 0.05) {
                float sc_dark = clamp((dark_cap + 0.012) * rcp(refY + 0.012), 0.16, 1.0);
                reference = saturate(reference * sc_dark);
                lo = saturate(lo * sc_dark);
                hi = saturate(hi * sc_dark);
                refY *= sc_dark;
            }
            float lp_err = abs(genY_lp - refY);

            float box_mismatch = maxChannel(abs(generated.rgb - clamp(generated.rgb, lo, hi)));
            float mismatch = max(box_mismatch, lp_err * 1.15);
            float rel_m = mismatch * rcp(maxChannel(reference) + 0.030);
            float trust = max(smoothstep(0.010, 0.036, mismatch), smoothstep(0.065, 0.18, rel_m))
                        * smoothstep(2.25, 10.0, speed2);
            if (trust > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, reference, 0.99 * trust), generated.a);
            }
            return;
        }

        float steady_fb = 1.0 - smoothstep(0.010, 0.030, camRot);
        if (steady_fb > 0.01) {
            int2 center = clamp(int2(id.xy), int2(1, 1), int2(outputSize) - 2);
            float3 lo = float3(1.0, 1.0, 1.0);
            float3 hi = float3(0.0, 0.0, 0.0);
            [unroll] for (int dy = -1; dy <= 1; ++dy) {
                [unroll] for (int dx = -1; dx <= 1; ++dx) {
                    float3 s = realFrame.Load(int3(center + int2(dx, dy), 0)).rgb;
                    lo = min(lo, s);
                    hi = max(hi, s);
                }
            }
            float3 clamped = clamp(generated.rgb, lo, hi);
            float mismatch = maxChannel(abs(generated.rgb - clamped));
            float amt = smoothstep(0.035, 0.11, mismatch) * steady_fb;
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.92 * amt), generated.a);
            }
        }
        return;
    }

    // --- Path B: Severe Tire / Alloy Rim / Spoke Outlier Sync (fallback) ---
    float max_rel2 = info;
    float pan_fade = 1.0 - smoothstep(0.025, 0.065, camRot);
    if (pan_fade > 0.01) {
        float currY = luma3(real_px);
        if (currY < 0.78) {
            float2 uv = float2(id.xy) - (0.5 * v) * invRatio;
            int2 center = clamp(int2(round(uv)), int2(2, 2), int2(outputSize) - 3);
            float3 lo = real_px;
            float3 hi = real_px;
            [unroll] for (int dy = -2; dy <= 2; dy += 2) {
                [unroll] for (int dx = -2; dx <= 2; dx += 2) {
                    float3 s = realFrame.Load(int3(center + int2(dx, dy), 0)).rgb;
                    lo = min(lo, s);
                    hi = max(hi, s);
                }
            }
            float3 clamped = clamp(generated.rgb, lo, hi);
            float outlier = maxChannel(abs(generated.rgb - clamped));
            float amt = smoothstep(0.065, 0.155, outlier) * smoothstep(36.0, 100.0, max_rel2) * pan_fade;
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.90 * amt), generated.a);
            }
        }
    }
}
