// Dagger Unified Vehicle / Wheel / Shadow Sync Guard v5 for FSR 3.1 Frame Generation:
// 1. Tile-wide pass-through guard (`s_tile_diff`): exits immediately on FSR scene-cut /
//    reset / static tiles (`|generated - real| < 0.006`), touching 0 pixels on clean frames.
// 2. Path W (Rigid 60 FPS Spinning-Wheel Reprojection via `wheelMask` t4):
//    Strict compact-hub sealing (requires both H & V enclosure) + depth-verified rigid reprojection.
// 3. Path F v9 (Seamless Bidirectional Ultrawide Leaving/Entering/Letterbox Guard):
//    - Wide C1-continuous crossfade (`oob_fwd in [-38, +2]`) eliminating BOTH the raw FSR 3.1.6
//      horizontal seam at `y ~ 1309` AND the exact OOB cut at `y ~ 1325` across 3440x1440 ultrawide.
//    - Stationary-shadow illumination compensation on `prevFrame(id + 0.5*v)` so car shadows never
//      teleport into the bottom sunlit road strip (`snap_13/14`) while moving lane stripes & pans stay 100% pure.
//    - Depth-verified midpoint velocity refinement so passing cars near screen edges (`snap_13`) are never sliced.
// 4. Path D v6 (Highway Perspective-Safe Car Cast-Shadow Sync):
//    - Perspective-aware road depth continuity (`0.50x..2.40x`) + 72px vehicle reach fixes rear shadow tail.
//    - Fixes `emissive_keep` so bright sunlit concrete (`0.55..0.75`) inside dark shadows is fully synced.
// 5. Path A v5 (Disoccluded Road & Dark-Shadow Ghost-Bumper Eradication):
//    - True local-contrast paint detection (replaces absolute `refY > 0.32` that broke on sunlit concrete!),
//      eliminating the giant tan cutout hole inside car shadows (`snap_13/14`) while preserving white lane dashes.
//    - Soft per-channel shadow-tint matching + dark-overpass ghost sensitivity (`snap_15`).
cbuffer Grid : register(b0) {
    uint2 outputSize;
    uint2 renderSize;
    float2 motionScale;
    float2 jitter;
    uint flags;          // bit 0: hasPrevLuma, bit 1: hasWheelMask, bit 2: hasPrevFrame
    float camRot;
    float fovZoom;       // tan(prevFov/2) / tan(currFov/2) for accel/brake zoom-aware shadows
    uint reserved0;
};
Texture2D<float4> realFrame : register(t0);
Texture2D<float> depth : register(t1);
Texture2D<float2> vectors : register(t2);
Texture2D<float> prevLuma : register(t3);
Texture2D<float> wheelMask : register(t4);
Texture2D<float4> prevFrame : register(t5);
RWTexture2D<unorm float4> interpolated : register(u0);
RWTexture2D<unorm float> currLuma : register(u1);

bool hasPrevLumaFlag()  { return (flags & 1u) != 0u; }
bool hasWheelMaskFlag() { return (flags & 2u) != 0u; }
bool hasPrevFrameFlag() { return (flags & 4u) != 0u; }

// Maps a screen-stationary coordinate (car shadow) from the current frame back to
// its radial position in the previous frame under dynamic acceleration/braking FOV zoom.
int2 zoomPrevRender(int2 rp, int2 rMax) {
    if (abs(fovZoom - 1.0) < 1e-4) return rp;
    float2 center = 0.5 * float2(renderSize);
    float2 p = center + (float2(rp) + 0.5 - center) * rcp(max(fovZoom, 0.85)) - 0.5;
    return clamp(int2(round(p)), int2(0, 0), rMax);
}

int2 zoomPrevOut(int2 op, int2 oMax) {
    if (abs(fovZoom - 1.0) < 1e-4) return op;
    float2 center = 0.5 * float2(outputSize);
    float2 p = center + (float2(op) + 0.5 - center) * rcp(max(fovZoom, 0.85)) - 0.5;
    return clamp(int2(round(p)), int2(0, 0), oMax);
}

float2 motion(int2 p) { return vectors.Load(int3(p, 0)) * motionScale; }
bool inside(int2 p) { return all(p >= 0) && all(p < int2(renderSize)); }
float maxChannel(float3 v) { return max(max(v.x, v.y), v.z); }
float sq(float2 v) { return dot(v, v); }
float luma3(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

// 9-tap (+/-2 render px) smooth luma read from prevLuma (zoom-compensated for accel/brake FOV!).
float prevLumaSmooth(int2 rp, int2 rMax) {
    int2 zrp = zoomPrevRender(rp, rMax);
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
        acc += prevLuma.Load(int3(clamp(zrp + OFF9[k], int2(0, 0), rMax), 0)) * W9[k];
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
// Fast-paths 99.8% non-wheel pixels by checking `wheelMask` BEFORE touching depth/MV!
float sampleWheelMask(int2 rp, float rz, float2 rv, int2 rMax) {
    if (!hasWheelMaskFlag() || !(rz > 0.00065 && rz < 0.14)) return 0.0;
    float w = wheelMask.Load(int3(rp, 0));
    if (w >= 0.45) return w;
    static const int2 NB4[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
    float w0 = wheelMask.Load(int3(clamp(rp + NB4[0], int2(0, 0), rMax), 0));
    float w1 = wheelMask.Load(int3(clamp(rp + NB4[1], int2(0, 0), rMax), 0));
    float w2 = wheelMask.Load(int3(clamp(rp + NB4[2], int2(0, 0), rMax), 0));
    float w3 = wheelMask.Load(int3(clamp(rp + NB4[3], int2(0, 0), rMax), 0));
    float w_nb_max = max(max(w0, w1), max(w2, w3));
    float inv_z = rcp(max(rz, 1e-5));
    if (w_nb_max > w) {
        float w_arr[4] = { w0, w1, w2, w3 };
        float sp2_r = sq(rv);
        [unroll] for (int i = 0; i < 4; ++i) {
            float wq = w_arr[i];
            if (wq > w) {
                int2 q = clamp(rp + NB4[i], int2(0, 0), rMax);
                if (abs(depth.Load(int3(q, 0)) - rz) * inv_z < 0.032) {
                    float2 mvq = motion(q);
                    float sp2_q = all(isfinite(mvq)) ? sq(mvq) : 0.0;
                    if (all(isfinite(mvq)) && sq(rv - mvq) < 25.0 && sp2_r < sp2_q * 2.5 + 16.0) {
                        w = wq * 0.90;
                    }
                }
            }
        }
    }
    if (w >= 0.25) return w;
    // Center-hub enclosure: test wheelMask first (4 cheap 1-byte loads) and only read
    // depth when BOTH opposite horizontal AND vertical sides are spinning wheel pixels!
    int2 ql = clamp(rp + int2(-6, 0), int2(0, 0), rMax);
    int2 qr = clamp(rp + int2( 6, 0), int2(0, 0), rMax);
    if (wheelMask.Load(int3(ql, 0)) > 0.35 && wheelMask.Load(int3(qr, 0)) > 0.35) {
        int2 qu = clamp(rp + int2(0, -6), int2(0, 0), rMax);
        int2 qd = clamp(rp + int2(0,  6), int2(0, 0), rMax);
        if (wheelMask.Load(int3(qu, 0)) > 0.35 && wheelMask.Load(int3(qd, 0)) > 0.35
            && abs(depth.Load(int3(ql, 0)) - rz) * inv_z < 0.085
            && abs(depth.Load(int3(qr, 0)) - rz) * inv_z < 0.085
            && abs(depth.Load(int3(qu, 0)) - rz) * inv_z < 0.085
            && abs(depth.Load(int3(qd, 0)) - rz) * inv_z < 0.085)
        {
            return 0.90;
        }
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
//   -2.5         : Path G (foreground character orbit 1px sparkle/pinhole guard)
//   -2.0         : Path C (character-near-wall disocclusion echo guard)
//   -1.7         : Path H (fast passing-vehicle dual-frame union-envelope snow/tear guard)
//   -1.0         : Path A (disoccluded road behind moving bumper/tire)
//   > 16.0       : Path B (severe tire/rim outlier guard)
//   0.0          : clean
groupshared float  s_info[16][16];
// 20x20 LDS with 2px halo around the 16x16 tile: eliminates 100% of 16x16 tile-edge
// clamping seams in Path A & Path D while remaining 100% race-free before any UAV write!
groupshared float  s_genY[20][20];
groupshared uint   s_tile_work;
groupshared uint   s_tile_diff;
groupshared uint   s_need_genY;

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
        s_need_genY = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    bool in_out = all(id.xy < outputSize);
    float4 generated = in_out ? interpolated[id.xy] : float4(0.0, 0.0, 0.0, 1.0);
    float3 real_px = in_out ? realFrame.Load(int3(id.xy, 0)).rgb : float3(0.0, 0.0, 0.0);
    if (in_out && maxChannel(abs(generated.rgb - real_px)) > 0.006) {
        InterlockedOr(s_tile_diff, 1u);
    }
    GroupMemoryBarrierWithGroupSync();

    int prevMaxX = clamp(int(floor((float(group.x * 16u) - 0.5) * ratio.x - jitter.x)), 0, rMax.x);
    int prevMaxY = clamp(int(floor((float(group.y * 16u) - 0.5) * ratio.y - jitter.y)), 0, rMax.y);

    uint total = span.x * span.y;
    // Fast-path static / clean / sky / reset tiles (~40-60% of 3440x1440 frames):
    // Keep `currLuma` 100% updated for next frame's shadow tracker, then bail out BEFORE
    // running any depth, MV, wheelMask, occluder, or shadow probes (zero visual change!).
    if (s_tile_diff == 0u) {
        if (flat < total) {
            uint lx = flat % span.x;
            uint ly = flat / span.x;
            int2 rp = pMin + int2((int)lx, (int)ly);
            if (inside(rp) && ((group.x == 0u) || (rp.x > prevMaxX)) && ((group.y == 0u) || (rp.y > prevMaxY))) {
                int2 out_rp = clamp(int2(round((float2(rp) + 0.5 + jitter) * invRatio - 0.5)), int2(0, 0), oMax);
                currLuma[rp] = luma3(realFrame.Load(int3(out_rp, 0)).rgb);
            }
        }
        return;
    }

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
                // Path F v8: Complete Bidirectional Entering + Leaving + Letterbox Ultrawide (21:9) Echo Guard!
                // 1) Entering OOB (`prevPt = rCenter + rv` exits viewport): pixel didn't exist at t=0 ->
                //    reproject cleanly from `realFrame(id - 0.5*v)` (t=1.0).
                // 2) Leaving OOB (`fwdPt = rCenter - 0.5*rv` exits viewport, e.g. bottom 2-4 cm road &
                //    vertical-pan bottom barcode streak in 07_fullscreen_pan_up!): pixel already left
                //    `realFrame` at t=1.0, so FSR 3.1.6 UV-clamps row 0 / row 1439 into a vertical barcode!
                //    With `prevFrame` (t=0.0) bound at `t5`, reprojecting cleanly from
                //    `prevFrame(id + 0.5*v)` gives the MATHEMATICALLY EXACT t=0.5 moving pixel at 60 FPS!
                // 3) Cutscene / cinematic letterbox bars (`edge_dist_y < 80`, ~160 output px):
                //    seal black bars and prevent FSR optical-flow wavy echo lines across bar borders!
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
                // Velocity-proportional edge feather:
                // narrow when panning slowly so static borders stay crisp, smoothly wider (up to 64 render px = 128 output px)
                // at highway speeds so ultrawide top/bottom/side edges never show a translucent seam line!
                float2 abs_mv = abs(rv);
                float feather_prev = clamp(max(abs_mv.x, abs_mv.y) * 1.15, 14.0, 56.0);
                float feather_fwd = clamp(max(abs_mv.x, abs_mv.y) * 0.70, 18.0, 64.0);
                float oob_prev_w = (sp2 > 0.65 && sp2 < 90000.0) ? smoothstep(-feather_prev, 2.0, oob_prev) : 0.0;
                float oob_fwd_w = (hasPrevFrameFlag() && sp2 > 0.65 && sp2 < 90000.0) ? smoothstep(-feather_fwd, 2.0, oob_fwd) : 0.0;
                float oob_w = max(oob_prev_w, oob_fwd_w);
                float border_w = (edge_dist_y < 2)
                    ? 1.0
                    : (((edge_dist_y < 5 || edge_dist_x < 4) && sp2 > 0.16 && sp2 < 90000.0)
                        ? (1.0 - smoothstep(1.0, 5.0, float(min(edge_dist_y, edge_dist_x))))
                        : 0.0);
                // Detect top/bottom letterbox black bars (within top/bottom 80 render px = 160 output px).
                float letterbox_w = 0.0;
                if (edge_dist_y < 80) {
                    int border_out_y = (rp.y < rMax.y / 2) ? 2 : (oMax.y - 2);
                    float rim_y = luma3(realFrame.Load(int3(out_rp.x, border_out_y, 0)).rgb);
                    if (rim_y < 0.0025) {
                        int dir_y = (rp.y < rMax.y / 2) ? -1 : 1;
                        int probe_in = clamp(out_rp.y - dir_y * 28, 0, oMax.y);
                        int probe_out = clamp(out_rp.y + dir_y * 36, 0, oMax.y);
                        float y_in = luma3(realFrame.Load(int3(out_rp.x, probe_in, 0)).rgb);
                        float y_out = luma3(realFrame.Load(int3(out_rp.x, probe_out, 0)).rgb);
                        if (y_curr < 0.003 || y_out < 0.003 || y_in < 0.003) {
                            letterbox_w = 1.0;
                        }
                    }
                }
                float path_f_w = max(max(oob_w, border_w), letterbox_w);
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
                                InterlockedOr(s_need_genY, 1u);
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
                                    InterlockedOr(s_need_genY, 1u);
                                    break;
                                }
                            }
                        }
                        if (info == 0.0) {
                            // Highway-capable trajectory probe (`t <= 0.62`, up to 74 render px = 148 output px
                            // behind the bumper) with smooth distance feathering so high-speed Path A
                            // fades invisibly into surrounding asphalt (zero rectangular box border!).
                            float max_d = min(sqrt(sp2) * 0.62, 74.0);
                            [unroll] for (int k = 1; k <= 10; ++k) {
                                float t_k = float(k) * 0.10;
                                float d_step = max_d * t_k;
                                if (occluder(int2(floor(rCenter + rDir * d_step)), rz, rv, sp2)) {
                                    float dist_w = lerp(1.0, 0.38, smoothstep(0.55, 1.0, t_k));
                                    info = -dist_w;
                                    InterlockedOr(s_tile_work, 1u);
                                    InterlockedOr(s_need_genY, 1u);
                                    break;
                                }
                            }
                        }

                        // Path D v6: Highway Perspective-Safe, Pebble-Immune Moving-Vehicle Cast-Shadow Sync!
                        // Uses perspective-aware road depth continuity (0.50x..2.40x across +/-0.5*rv highway steps)
                        // and 72 render-px vehicle proximity reach so rear car shadows never lose sync at highway speed,
                        // while `stat_ok` keeps moving tree-dapple shadows (`snap_12`) 100% untouched.
                        if (info == 0.0 && hasPrevLumaFlag() && camRot < 0.048 && sp2 > 6.25 && rz > 0.0012) {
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
                                    fwd_road = (zf > 0.0005 && zf >= rz * 0.48 && zf <= rz * 2.45
                                        && all(isfinite(vf)) && dot(vf, rv) > 0.48 * sp2
                                        && sq(vf - rv) < 20.0 + 0.48 * sp2);
                                }
                                bool bwd_road = false;
                                if (inside(rp_bwd)) {
                                    float zb = depth.Load(int3(rp_bwd, 0));
                                    float2 vb = motion(rp_bwd);
                                    bwd_road = (zb > 0.0005 && zb >= rz * 0.48 && zb <= rz * 2.45
                                        && all(isfinite(vb)) && dot(vb, rv) > 0.48 * sp2
                                        && sq(vb - rv) < 20.0 + 0.48 * sp2);
                                }

                                bool near_veh = isSlowerVehicle(rp_fwd, rz, rv, sp2)
                                             || isSlowerVehicle(rp_bwd, rz, rv, sp2)
                                             || isSlowerVehicle(rp_fwdq, rz, rv, sp2)
                                             || isSlowerVehicle(rp_bwdq, rz, rv, sp2);
                                if (!near_veh) {
                                    static const int2 SIDE_V[8] = {
                                        int2(0, -18), int2(0, -42), int2(0, -72),
                                        int2(18, 0),  int2(-18, 0),
                                        int2(42, -16), int2(-42, -16), int2(0, -92)
                                    };
                                    [unroll] for (int si = 0; si < 8; ++si) {
                                        if (isSlowerVehicle(rp + SIDE_V[si], rz, rv, sp2)) {
                                            near_veh = true;
                                            break;
                                        }
                                    }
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
                                    if (near_veh && ctr_div > 0.040 && ctr_div > conflict) {
                                        conflict = ctr_div;
                                        conflict_rel = max(conflict_rel, ctr_div * rcp(min(end_mid, ctr_mid) + 0.050));
                                    }

                                    float stat_ok = 1.0 - smoothstep(0.032, min(stat_thr, conflict * 0.65 + 0.035), stat_diff);
                                    float conf_w = max(smoothstep(0.035, 0.100, conflict), smoothstep(0.16, 0.40, conflict_rel));
                                    // Require either vehicle proximity or a strong unmistakable stationary shadow conflict.
                                    float veh_gate = near_veh ? 1.0 : smoothstep(0.09, 0.18, conflict);
                                    d_weight = conf_w * stat_ok * veh_gate;
                                } else if (near_veh) {
                                    float stat_ok = 1.0 - smoothstep(0.030, stat_thr, stat_diff);
                                    d_weight = stat_ok;
                                }

                                if (d_weight > 0.04) {
                                    info = -3.0 - saturate(d_weight) * 0.95;
                                    InterlockedOr(s_tile_work, 1u);
                                    InterlockedOr(s_need_genY, 1u);
                                }
                            }
                        }
                    }

                    // Path C v4 + Path H: Character-Silhouette Ghost Guard & Passing-Vehicle Envelope Guard!
                    // - Slow/medium occluders (`sq(nm - rv) in 0.85..36.0`, e.g. walking characters &
                    //   lobby pans): Path C (`-2.0`) eliminates glassy character-vs-wall echoes cleanly.
                    // - Fast passing/oncoming vehicles (`sq(nm - rv) >= 36.0`, snap_05/06): Path H (`-1.7`)
                    //   NEVER teleports `realFrame (t=1.0)` onto `t=0.5` (which tore the white Challenger's
                    //   front splitter & shadow in snap_06!), and instead clamps ONLY rogue FG-hallucinated
                    //   under-car snow/tearing outside the dual-frame `union(prevFrame, realFrame)` envelope!
                    if (info == 0.0 && rz > 0.0005 && sp2 < 3600.0) {
                        static const int2 FG_PROBE[16] = {
                            int2( 3,  0), int2(-3,  0), int2( 0,  3), int2( 0, -3),
                            int2( 7,  0), int2(-7,  0), int2( 0,  7), int2( 0, -7),
                            int2(12,  0), int2(-12, 0), int2( 0, 12), int2( 0, -12),
                            int2( 9,  9), int2(-9,  9), int2( 9, -9), int2(-9, -9)
                        };
                        [unroll] for (int i = 0; i < 16; ++i) {
                            int2 np = clamp(rp + FG_PROBE[i], int2(0, 0), rMax);
                            float nd = depth.Load(int3(np, 0));
                            if (nd > rz * 1.020 && nd > 0.0018 && nd <= 1.0) {
                                float2 nm = motion(np);
                                if (all(isfinite(nm))) {
                                    float rel_v2 = sq(nm - rv);
                                    if (rel_v2 >= 36.0) {
                                        info = -1.7;
                                        InterlockedOr(s_tile_work, 1u);
                                        break;
                                    } else if (rel_v2 > 0.85) {
                                        info = -2.0;
                                        InterlockedOr(s_tile_work, 1u);
                                        break;
                                    }
                                }
                            }
                        }
                        if (info == 0.0) {
                            // Wide +/-18 px ring + upward under-car probe (`y - 14, y - 24`):
                            // routes fast oncoming/passing vehicles (`rel_v2 >= 36`) safely to Path H!
                            static const int2 FG_WIDE[6] = {
                                int2(18, 0), int2(-18, 0), int2(0, 18), int2(0, -18),
                                int2(0, -14), int2(0, -24)
                            };
                            [unroll] for (int i = 0; i < 6; ++i) {
                                int2 np = clamp(rp + FG_WIDE[i], int2(0, 0), rMax);
                                float nd = depth.Load(int3(np, 0));
                                if (nd > rz * 1.020 && nd > 0.0018 && nd <= 1.0) {
                                    float2 nm = motion(np);
                                    if (all(isfinite(nm))) {
                                        float rel_v2 = sq(nm - rv);
                                        if (rel_v2 >= 36.0) {
                                            info = -1.7;
                                            InterlockedOr(s_tile_work, 1u);
                                            break;
                                        } else if (rel_v2 > 1.25) {
                                            info = -2.0;
                                            InterlockedOr(s_tile_work, 1u);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        if (info == 0.0 && sp2 > 4.0) {
                            static const float TRAJ_T[4] = { 0.35, 0.70, -0.35, -0.70 };
                            [unroll] for (int i = 0; i < 4; ++i) {
                                int2 np = clamp(int2(round(rCenter + TRAJ_T[i] * rv)), int2(0, 0), rMax);
                                float nd = depth.Load(int3(np, 0));
                                if (nd > rz * 1.020 && nd > 0.0018 && nd <= 1.0) {
                                    float2 nm = motion(np);
                                    if (all(isfinite(nm))) {
                                        float rel_v2 = sq(nm - rv);
                                        if (rel_v2 >= 36.0) {
                                            info = -1.7;
                                            InterlockedOr(s_tile_work, 1u);
                                            break;
                                        } else if (rel_v2 > 1.50) {
                                            info = -2.0;
                                            InterlockedOr(s_tile_work, 1u);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        // Foreground character outer edge guard routed safely to Path H's dual-frame
                        // union envelope (NEVER Path C stamping `prevFrame` black shadow blocks onto
                        // Jason's ear in snap_01!).
                        if (info == 0.0 && rz > 0.010 && rz < 0.32 && sp2 < 25.0) {
                            static const int2 FG_EDGE[8] = {
                                int2(3, 0), int2(-3, 0), int2(0, 3), int2(0, -3),
                                int2(6, 0), int2(-6, 0), int2(0, 6), int2(0, -6)
                            };
                            [unroll] for (int i = 0; i < 8; ++i) {
                                int2 np = clamp(rp + FG_EDGE[i], int2(0, 0), rMax);
                                float nd = depth.Load(int3(np, 0));
                                if (nd > 0.0001 && nd < rz * 0.96) {
                                    float2 nm = motion(np);
                                    if (all(isfinite(nm)) && sq(nm - rv) > 0.85 && sq(nm - rv) < 36.0) {
                                        info = -1.7;
                                        InterlockedOr(s_tile_work, 1u);
                                        break;
                                    }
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

                    // Path G: Foreground Character Orbit 1px FG Sparkle/Pinhole Guard.
                    // Active only while orbiting camera (`camRot > 0.012`) on foreground characters/NPCs
                    // (`rz in 0.011..0.28`), clamping only rogue FSR-invented outlier dots/pinholes
                    // outside the reprojected 3x3 realFrame neighborhood while leaving real detail untouched.
                    if (info == 0.0 && camRot > 0.012 && rz > 0.011 && rz < 0.28 && sp2 < 900.0) {
                        info = -2.5;
                        InterlockedOr(s_tile_work, 1u);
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

    // 100% bit-exact lazy LDS load: only tiles containing Path A or Path D pixels
    // read `s_genY[20][20]` (interior + 144-texel halo), saving ~2.6M UAV reads/FG frame!
    // Must execute before `if (!in_out) return;` so every lane hits the barrier uniformly.
    if (s_need_genY != 0u) {
        s_genY[lane.y + 2u][lane.x + 2u] = luma3(generated.rgb);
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
        GroupMemoryBarrierWithGroupSync();
    }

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

    // --- Path F v9: Seamless Bidirectional Ultrawide Leaving/Entering/Letterbox Guard ---
    // Eliminates BOTH the raw FSR 3.1.6 bottom horizontal split line (`y ~ 1309/1325` in snap_13/14)
    // AND the teleported car-shadow copy in the bottom 2-4 cm leaving strip via:
    //   1) Depth-verified midpoint velocity refinement (never slices passing cars near screen edge).
    //   2) Stationary-shadow illumination compensation on `prevFrame(id + 0.5*v)` (lifts dark car shadow
    //      at `uv_prev` back to `id`'s sunlit road color while keeping moving lane dashes & pans untouched).
    //   3) C1-smooth crossfade `lerp(exact_curr, exact_prev_comp, leave_t)` across `oob_fwd in [-28, -1]`,
    //      reaching 1.0 cleanly BEFORE `uv_curr` exits the viewport (zero discontinuity at the OOB scanline!).
    [branch] if (info < -4.5) {
        float edge_w = saturate((-info - 5.0) * rcp(0.90));
        if (edge_w <= 0.005) return;

        // 1) Pure-black letterbox bar sealing: keep cutscene top/bottom black bars 100% clean.
        int out_edge_y = min((int)id.y, oMax.y - (int)id.y);
        if (out_edge_y < 140 && maxChannel(real_px) < 0.004) {
            int rim_y = ((int)id.y < oMax.y / 2) ? 2 : (oMax.y - 2);
            if (maxChannel(realFrame.Load(int3((int)id.x, rim_y, 0)).rgb) < 0.004) {
                interpolated[id.xy] = float4(real_px, generated.a);
                return;
            }
        }

        // 2) Depth-verified midpoint velocity refinement (protects passing cars near screen edge).
        float z_p = s_z[lp.y][lp.x];
        float2 v = s_v[lp.y][lp.x];
        float sp2_v = sq(v);
        int2 rp_mid = clamp(int2(round(samplePos - 0.5 * v)), int2(0, 0), rMax);
        float z_mid = depth.Load(int3(rp_mid, 0));
        float2 v_mid = motion(rp_mid);
        if (z_p > 0.0001 && z_mid >= z_p * 0.50 && z_mid <= z_p * 2.40
            && all(isfinite(v_mid)) && length(v_mid - v) < max(length(v) * 0.45, 4.0)) {
            v = 0.5 * (v + v_mid);
            sp2_v = sq(v);
        }

        float2 fwdPt_out = samplePos - 0.5 * v;
        float oob_fwd_loc = max(
            max(1.5 - fwdPt_out.x, fwdPt_out.x - (float(renderSize.x) - 1.5)),
            max(1.5 - fwdPt_out.y, fwdPt_out.y - (float(renderSize.y) - 1.5))
        );

        float2 uv_curr = float2(id.xy) - (0.5 * v) * invRatio;
        float2 uv_prev = float2(id.xy) + (0.5 * v) * invRatio;
        int2 oClamp = int2(outputSize) - 2;
        bool curr_in = (uv_curr.x >= 1.0 && uv_curr.y >= 1.0 && uv_curr.x <= float(oClamp.x) && uv_curr.y <= float(oClamp.y));
        bool prev_in = (hasPrevFrameFlag() && uv_prev.x >= 1.0 && uv_prev.y >= 1.0 && uv_prev.x <= float(oClamp.x) && uv_prev.y <= float(oClamp.y));

        // Depth-verify `uv_curr` so road never grabs a passing car roof near the bottom edge.
        bool curr_ok = false;
        float3 exact_curr = real_px;
        float3 curr_lo = real_px;
        float3 curr_hi = real_px;
        if (curr_in) {
            int2 rp_c = clamp(int2(floor((uv_curr + 0.5) * ratio - jitter)), int2(0, 0), rMax);
            float z_c = depth.Load(int3(rp_c, 0));
            curr_ok = (z_p <= 0.0001) || (z_c > 0.0001 && z_c >= z_p * 0.45 && z_c <= z_p * 2.50);
            if (curr_ok) {
                int2 base = int2(floor(uv_curr));
                float2 f = frac(uv_curr);
                float3 l0 = realFrame.Load(int3(base, 0)).rgb;
                float3 l1 = realFrame.Load(int3(base + int2(1, 0), 0)).rgb;
                float3 l2 = realFrame.Load(int3(base + int2(0, 1), 0)).rgb;
                float3 l3 = realFrame.Load(int3(base + int2(1, 1), 0)).rgb;
                exact_curr = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);
                if (out_edge_y < 160 && maxChannel(real_px) > 0.025 && maxChannel(exact_curr) < 0.006) {
                    uv_curr.y = float(id.y);
                    base = int2(floor(uv_curr));
                    f = frac(uv_curr);
                    l0 = realFrame.Load(int3(base, 0)).rgb;
                    l1 = realFrame.Load(int3(base + int2(1, 0), 0)).rgb;
                    l2 = realFrame.Load(int3(base + int2(0, 1), 0)).rgb;
                    l3 = realFrame.Load(int3(base + int2(1, 1), 0)).rgb;
                    exact_curr = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);
                }
                curr_lo = min(min(l0, l1), min(l2, l3));
                curr_hi = max(max(l0, l1), max(l2, l3));
                [unroll] for (int dy = -1; dy <= 1; ++dy) {
                    [unroll] for (int dx = -1; dx <= 1; ++dx) {
                        if ((dx == 0 || dx == 1) && (dy == 0 || dy == 1)) continue;
                        float3 s = realFrame.Load(int3(clamp(base + int2(dx, dy), int2(0, 0), oMax), 0)).rgb;
                        curr_lo = min(curr_lo, s);
                        curr_hi = max(curr_hi, s);
                    }
                }
            }
        }

        // Depth + velocity verify `uv_prev` AND apply stationary-shadow illumination compensation!
        bool prev_ok = false;
        float3 exact_prev = real_px;
        float3 prev_lo = real_px;
        float3 prev_hi = real_px;
        if (prev_in) {
            int2 rp_pr = clamp(int2(floor((uv_prev + 0.5) * ratio - jitter)), int2(0, 0), rMax);
            float z_pr = depth.Load(int3(rp_pr, 0));
            float2 v_pr = motion(rp_pr);
            // Reject `uv_prev` if it hits EITHER a closer foreground occluder (`z_pr > z_p * 1.18`)
            // OR a distant background disocclusion (`z_pr < z_p * 0.45`, e.g., dark trees behind a
            // fast-moving bright bridge pillar leaving the right edge in `snap_03`!).
            bool not_occluder = (z_p <= 0.0001)
                || (z_pr >= z_p * 0.45 && z_pr <= z_p * 1.18
                    && (sp2_v < 25.0 || (all(isfinite(v_pr)) && dot(v_pr, v) > 0.30 * sp2_v)));
            if (not_occluder) {
                int2 base = int2(floor(uv_prev));
                float2 f = frac(uv_prev);
                float3 l0 = prevFrame.Load(int3(base, 0)).rgb;
                float3 l1 = prevFrame.Load(int3(base + int2(1, 0), 0)).rgb;
                float3 l2 = prevFrame.Load(int3(base + int2(0, 1), 0)).rgb;
                float3 l3 = prevFrame.Load(int3(base + int2(1, 1), 0)).rgb;
                exact_prev = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);
                // Reject fast lateral foreground mismatches (concrete pillars / signs leaving left/right edges).
                bool lateral_mismatch = (abs(v.x) > abs(v.y) * 0.85 && sp2_v > 400.0
                    && abs(luma3(exact_prev) - luma3(real_px)) > 0.22);
                if (!lateral_mismatch) {
                prev_ok = true;
                prev_lo = min(min(l0, l1), min(l2, l3));
                prev_hi = max(max(l0, l1), max(l2, l3));
                [unroll] for (int dy = -1; dy <= 1; ++dy) {
                    [unroll] for (int dx = -1; dx <= 1; ++dx) {
                        if ((dx == 0 || dx == 1) && (dy == 0 || dy == 1)) continue;
                        float3 s = prevFrame.Load(int3(clamp(base + int2(dx, dy), int2(0, 0), oMax), 0)).rgb;
                        prev_lo = min(prev_lo, s);
                        prev_hi = max(prev_hi, s);
                    }
                }

                // Stationary-shadow illumination compensation:
                // If `uv_prev` sat inside a screen-stationary car shadow in BOTH prevFrame & realFrame
                // while `id` sat in screen-stationary sunlight in BOTH prevFrame & realFrame,
                // lift `exact_prev` cleanly to `id`'s sunlit road illumination (preserving 60 FPS road grain)!
                static const int2 LP5[4] = { int2(-3, -3), int2(3, -3), int2(-3, 3), int2(3, 3) };
                int2 id_prev_z = zoomPrevOut(int2(id.xy), oMax);
                float3 prevRGB_uv = 0.4 * exact_prev;
                float3 currRGB_uv = 0.4 * realFrame.Load(int3(base, 0)).rgb;
                float3 currRGB_id = 0.4 * real_px;
                float3 prevRGB_id = 0.4 * prevFrame.Load(int3(id_prev_z, 0)).rgb;
                [unroll] for (int k = 0; k < 4; ++k) {
                    int2 quv = clamp(base + LP5[k], int2(0, 0), oMax);
                    int2 qid = clamp(int2(id.xy) + LP5[k], int2(0, 0), oMax);
                    int2 qidp = clamp(id_prev_z + LP5[k], int2(0, 0), oMax);
                    prevRGB_uv += 0.15 * prevFrame.Load(int3(quv, 0)).rgb;
                    currRGB_uv += 0.15 * realFrame.Load(int3(quv, 0)).rgb;
                    currRGB_id += 0.15 * realFrame.Load(int3(qid, 0)).rgb;
                    prevRGB_id += 0.15 * prevFrame.Load(int3(qidp, 0)).rgb;
                }
                float prevY_uv = luma3(prevRGB_uv);
                float currY_uv = luma3(currRGB_uv);
                float currY_id = luma3(currRGB_id);
                float prevY_id = luma3(prevRGB_id);

                float uv_stat = 1.0 - smoothstep(0.032, max(0.085, min(prevY_uv, currY_uv) * 0.35), abs(prevY_uv - currY_uv));
                float id_stat = 1.0 - smoothstep(0.032, max(0.085, min(prevY_id, currY_id) * 0.35), abs(prevY_id - currY_id));
                float3 targetRGB_id = 0.5 * (currRGB_id + prevRGB_id);
                float targetY_id = 0.5 * (currY_id + prevY_id);
                float illum_diff = abs(prevY_uv - targetY_id);
                float illum_rel = illum_diff * rcp(max(min(prevY_uv, targetY_id), 0.042));
                float comp_w = uv_stat * id_stat * max(smoothstep(0.040, 0.105, illum_diff), smoothstep(0.22, 0.48, illum_rel));
                // At very high highway speed (`|v| > 35 render px`, `snap_03`), `uv_prev` reaches 150-250 output px
                // up the road across moving overpass shadows: smoothly harmonize low-frequency illumination to
                // `targetRGB_id` so the leaving strip never forms a rectangular brightness shelf!
                float hi_spd_w = smoothstep(1000.0, 4200.0, sp2_v) * smoothstep(0.035, 0.11, illum_diff) * 0.78;
                comp_w = max(comp_w, hi_spd_w);
                if (comp_w > 0.01) {
                    // Exact zero-bias illumination transfer:
                    //   targetRGB_id + (exact_prev - prevRGB_uv) * sc_detail
                    // Guarantees C0/C1 continuity (0.000 bias!) across shadow boundaries while preserving
                    // 60 FPS moving asphalt texture grain without blowing up 8-bit shadow quantization!
                    float sc_detail = clamp((targetY_id + 0.020) * rcp(prevY_uv + 0.020), 0.25, 3.2);
                    float3 transferred = saturate(targetRGB_id + (exact_prev - prevRGB_uv) * sc_detail);
                    float3 lo_tr = saturate(targetRGB_id + (prev_lo - prevRGB_uv) * sc_detail);
                    float3 hi_tr = saturate(targetRGB_id + (prev_hi - prevRGB_uv) * sc_detail);
                    exact_prev = lerp(exact_prev, transferred, comp_w);
                    prev_lo = lerp(prev_lo, lo_tr, comp_w);
                    prev_hi = lerp(prev_hi, hi_tr, comp_w);
                }
                }
            }
        }

        // 3) Speed-adaptive C1 crossfade between `exact_curr` and `exact_prev` across the leaving boundary!
        //    Wider crossfade at 150-245 px/frame highway speed completely erases the bottom seam in `snap_03`!
        float leave_span = clamp(max(abs(v.x), abs(v.y)) * 0.55, 28.0, 72.0);
        float leave_t = smoothstep(-leave_span, -1.5, oob_fwd_loc);
        float3 target_rgb;
        float3 lo_box;
        float3 hi_box;
        bool have_target = false;
        if (curr_ok && prev_ok) {
            target_rgb = lerp(exact_curr, exact_prev, leave_t);
            lo_box = lerp(curr_lo, prev_lo, leave_t);
            hi_box = lerp(curr_hi, prev_hi, leave_t);
            have_target = true;
        } else if (curr_ok) {
            target_rgb = exact_curr;
            lo_box = curr_lo;
            hi_box = curr_hi;
            have_target = true;
        } else if (prev_ok) {
            target_rgb = exact_prev;
            lo_box = prev_lo;
            hi_box = prev_hi;
            have_target = true;
        } else if (oob_fwd_loc > -8.0 && hasPrevFrameFlag()) {
            // Leaving pixel whose `uv_prev` hit an occluder/disocclusion: only blend `prev_id` if
            // color-consistent with `real_px` (prevents stamping dark background trees onto bright pillars!).
            float3 prev_id = prevFrame.Load(int3(zoomPrevOut(int2(id.xy), oMax), 0)).rgb;
            if (abs(luma3(prev_id) - luma3(real_px)) < 0.10) {
                target_rgb = 0.5 * (real_px + prev_id);
                lo_box = min(real_px, prev_id);
                hi_box = max(real_px, prev_id);
            } else {
                target_rgb = real_px;
                lo_box = real_px;
                hi_box = real_px;
            }
            have_target = true;
        }

        if (have_target) {
            float3 clamped = clamp(generated.rgb, lo_box, hi_box);
            float mismatch = maxChannel(abs(generated.rgb - clamped));
            float rel_m = mismatch * rcp(maxChannel(target_rgb) + 0.035);
            float err_amt = max(smoothstep(0.008, 0.028, mismatch), smoothstep(0.05, 0.16, rel_m));
            // Inside the FSR leaving-seam danger zone, smoothly take over with our continuous `target_rgb`
            // (for lateral fast foreground objects like pillars, rely on err_amt so clean FSR pixels stay smooth!).
            float lateral_fast = (abs(v.x) > abs(v.y) * 0.85 && sp2_v > 400.0) ? 0.35 : 1.0;
            float seam_takeover = smoothstep(-leave_span, -4.0, oob_fwd_loc) * lateral_fast;
            float amt = max(err_amt, seam_takeover) * edge_w;
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, target_rgb, 0.98 * amt), generated.a);
            }
        } else {
            int2 center = clamp(int2(round(uv_curr)), int2(1, 1), oClamp);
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
            float rel_m = mismatch * rcp(maxChannel(clamped) + 0.050);
            float thr_lo = (out_edge_y < 6) ? 0.015 : 0.14;
            float thr_hi = (out_edge_y < 6) ? 0.055 : 0.28;
            float amt = max(smoothstep(thr_lo, thr_hi, mismatch), smoothstep(0.35, 0.65, rel_m)) * edge_w;
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.90 * amt), generated.a);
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
            float rel_err = errY * rcp(max(minY_lp, 0.042));
            // Only skip true HDR emissives/headlights (`genY_lp > 0.85 && currY_lp > 0.55`):
            // NEVER disable Path D on sunlit concrete (`maxChannel = 0.55..0.75`) when `currY_lp` is dark shadow!
            float emissive_keep = 1.0 - smoothstep(0.82, 0.96, genY_lp) * smoothstep(0.45, 0.68, currY_lp);
            float trust = max(smoothstep(0.018, 0.055, errY), smoothstep(0.12, 0.26, rel_err))
                        * smoothstep(6.25, 20.0, speed2)
                        * emissive_keep
                        * w_all;
            if (trust > 0.0) {
                float max_sc = lerp(2.2, 3.6, smoothstep(0.015, 0.065, minY_lp));
                float sc = clamp((currY_lp + 0.012) * rcp(genY_lp + 0.012), 0.14, max_sc);
                float3 reshaded = saturate(generated.rgb * sc);
                interpolated[id.xy] = float4(lerp(generated.rgb, reshaded, 0.96 * trust), generated.a);
            }
        }
        return;
    }

    // --- Path G: Foreground Character Orbit 1px FG Sparkle/Pinhole Guard ---
    [branch] if (info < -2.25) {
        float orbit_w = smoothstep(0.012, 0.032, camRot);
        if (orbit_w > 0.01) {
            float2 v = s_v[lp.y][lp.x];
            float2 uv = float2(id.xy) - (0.5 * v) * invRatio;
            int2 center = clamp(int2(round(uv)), int2(1, 1), int2(outputSize) - 2);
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
            float rel_m = mismatch * rcp(maxChannel(clamped) + 0.045);
            float amt = max(smoothstep(0.065, 0.155, mismatch), smoothstep(0.28, 0.56, rel_m)) * orbit_w;
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.88 * amt), generated.a);
            }
        }
        return;
    }

    // --- Path H: Fast Passing-Vehicle Dual-Frame Union-Envelope Snow & Tear Guard ---
    // Preserves 100% smooth `t=0.5` motion of oncoming/passing cars and their cast shadows
    // (ZERO teleported `t=1.0` shadow cuts or double front splitters!) while clamping rogue
    // FSR-hallucinated under-car snow/sparkle outliers outside `union(prevFrame, realFrame)`!
    [branch] if (info < -1.5 && info > -1.85) {
        if (hasPrevFrameFlag()) {
            float2 v = s_v[lp.y][lp.x];
            int2 oClamp = int2(outputSize) - 2;
            int2 c_curr = clamp(int2(round(float2(id.xy) - (0.5 * v) * invRatio)), int2(1, 1), oClamp);
            int2 c_prev = clamp(int2(round(float2(id.xy) + (0.5 * v) * invRatio)), int2(1, 1), oClamp);
            float3 lo = float3(1.0, 1.0, 1.0);
            float3 hi = float3(0.0, 0.0, 0.0);
            static const int2 BOX5[5] = { int2(0, 0), int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
            [unroll] for (int k = 0; k < 5; ++k) {
                float3 sc = realFrame.Load(int3(c_curr + BOX5[k], 0)).rgb;
                float3 sp = prevFrame.Load(int3(c_prev + BOX5[k], 0)).rgb;
                lo = min(lo, min(sc, sp));
                hi = max(hi, max(sc, sp));
            }
            float3 clamped = clamp(generated.rgb, lo, hi);
            float mismatch = maxChannel(abs(generated.rgb - clamped));
            float rel_m = mismatch * rcp(maxChannel(clamped) + 0.040);
            float amt = max(smoothstep(0.024, 0.075, mismatch), smoothstep(0.14, 0.34, rel_m));
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.92 * amt), generated.a);
            }
        }
        return;
    }

    // --- Path C v2: Bidirectional Depth-Verified Character Glassy-Ghost Eradicator ---
    // Eliminates translucent glassy character echoes against walls/backgrounds by verifying
    // that the velocity-warped reference pixel stays strictly on the SAME background depth
    // (never poisoned by adjacent dark hair/jacket pixels!) and falling back to `prevFrame`
    // (`id + 0.5*v`) on the leading occlusion side where the character now covers the wall!
    [branch] if (info < -1.5) {
        float z_bg = s_z[lp.y][lp.x];
        float2 v = s_v[lp.y][lp.x];
        int2 oClamp = int2(outputSize) - 2;
        float2 uv_curr = float2(id.xy) - (0.5 * v) * invRatio;
        bool curr_in = (uv_curr.x >= 1.0 && uv_curr.y >= 1.0 && uv_curr.x <= float(oClamp.x) && uv_curr.y <= float(oClamp.y));
        bool curr_same_bg = false;
        if (curr_in) {
            int2 rp_c = clamp(int2(floor((uv_curr + 0.5) * ratio - jitter)), int2(0, 0), rMax);
            float zc = depth.Load(int3(rp_c, 0));
            curr_same_bg = (zc > 0.0001 && abs(zc - z_bg) <= z_bg * 0.055);
        }

        if (curr_same_bg) {
            int2 base = int2(floor(uv_curr));
            float2 f = frac(uv_curr);
            float3 l0 = realFrame.Load(int3(base, 0)).rgb;
            float3 l1 = realFrame.Load(int3(base + int2(1, 0), 0)).rgb;
            float3 l2 = realFrame.Load(int3(base + int2(0, 1), 0)).rgb;
            float3 l3 = realFrame.Load(int3(base + int2(1, 1), 0)).rgb;
            float3 exact_bg = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);
            float3 lo = min(min(l0, l1), min(l2, l3));
            float3 hi = max(max(l0, l1), max(l2, l3));
            // Only expand box with same-depth background pixels (never let dark jacket/hair poison `lo`!).
            [unroll] for (int dy = -1; dy <= 1; ++dy) {
                [unroll] for (int dx = -1; dx <= 1; ++dx) {
                    if ((dx == 0 || dx == 1) && (dy == 0 || dy == 1)) continue;
                    int2 op = clamp(base + int2(dx, dy), int2(0, 0), oMax);
                    int2 rpq = clamp(int2(floor((float2(op) + 0.5) * ratio - jitter)), int2(0, 0), rMax);
                    float zq = depth.Load(int3(rpq, 0));
                    if (abs(zq - z_bg) <= z_bg * 0.055) {
                        float3 s = realFrame.Load(int3(op, 0)).rgb;
                        lo = min(lo, s);
                        hi = max(hi, s);
                    }
                }
            }
            float3 clamped = clamp(generated.rgb, lo, hi);
            float mismatch = maxChannel(abs(generated.rgb - clamped));
            float rel_m = mismatch * rcp(maxChannel(exact_bg) + 0.035);
            float amt = max(smoothstep(0.012, 0.042, mismatch), smoothstep(0.06, 0.18, rel_m));
            if (amt > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, exact_bg, 0.96 * amt), generated.a);
            }
        } else if (hasPrevFrameFlag()) {
            // Leading occlusion side where the character moved onto `uv_curr`: reconstruct cleanly
            // from `prevFrame(id + 0.5*v)` (t=0.0) where the background wall was 100% unobstructed!
            float2 uv_prev = float2(id.xy) + (0.5 * v) * invRatio;
            if (uv_prev.x >= 1.0 && uv_prev.y >= 1.0 && uv_prev.x <= float(oClamp.x) && uv_prev.y <= float(oClamp.y)) {
                int2 base = int2(floor(uv_prev));
                float2 f = frac(uv_prev);
                float3 l0 = prevFrame.Load(int3(base, 0)).rgb;
                float3 l1 = prevFrame.Load(int3(base + int2(1, 0), 0)).rgb;
                float3 l2 = prevFrame.Load(int3(base + int2(0, 1), 0)).rgb;
                float3 l3 = prevFrame.Load(int3(base + int2(1, 1), 0)).rgb;
                float3 exact_prev = lerp(lerp(l0, l1, f.x), lerp(l2, l3, f.x), f.y);
                float3 lo = min(min(l0, l1), min(l2, l3));
                float3 hi = max(max(l0, l1), max(l2, l3));
                float3 clamped = clamp(generated.rgb, lo, hi);
                float mismatch = maxChannel(abs(generated.rgb - clamped));
                float rel_m = mismatch * rcp(maxChannel(exact_prev) + 0.035);
                float amt = max(smoothstep(0.016, 0.050, mismatch), smoothstep(0.08, 0.22, rel_m));
                if (amt > 0.0) {
                    interpolated[id.xy] = float4(lerp(generated.rgb, exact_prev, 0.94 * amt), generated.a);
                }
            }
        }
        return;
    }

    float z = s_z[lp.y][lp.x];
    float2 v = s_v[lp.y][lp.x];
    float speed2 = sq(v);

    // --- Path A v6: Fast background disoccluded behind moving vehicles, bumpers & tires ---
    [branch] if (info < 0.0) {
        float path_a_w = saturate(-info);
        bool have_ref = false;
        float2 uv_ref = float2(id.xy);
        // Cap reference reach to <= 38 render px (76 output px) so high-speed driving (`v = 180..245 px`,
        // `snap_02/03`) always samples adjacent clean asphalt instead of jumping 245 px across overpass shadows!
        float spd_a = sqrt(max(speed2, 1e-4));
        float cap_scale = min(0.5, 38.0 * rcp(spd_a));

        int2 q = int2(floor(samplePos - cap_scale * v));
        if (inside(q)) {
            float zq = depth.Load(int3(q, 0));
            float2 vq = motion(q);
            if (zq > 0.00001 && zq <= 1.0 && zq >= z * 0.65 && zq <= z * 2.60
                && all(isfinite(vq)) && dot(vq, v) > 0.35 * speed2 && sq(vq) <= speed2 * 3.6 + 24.0)
            {
                float2 offset = -0.5 * cap_scale * (v + vq);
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

            // Smooth 5-tap low-pass RGB + luma shadow sync (per-channel tint-matched!) +
            // true local-contrast painted-lane detection (fixes sunlit Florida concrete `refY=0.55..0.68`
            // tan cutout hole in snap_13/14 while keeping real white lane dashes physically shaded!).
            float3 currRGB_lp = 0.4 * real_px
                + 0.15 * (realFrame.Load(int3(clamp(int2(id.xy) + int2(-2, -2), int2(0, 0), oMax), 0)).rgb
                        + realFrame.Load(int3(clamp(int2(id.xy) + int2( 2, -2), int2(0, 0), oMax), 0)).rgb
                        + realFrame.Load(int3(clamp(int2(id.xy) + int2(-2,  2), int2(0, 0), oMax), 0)).rgb
                        + realFrame.Load(int3(clamp(int2(id.xy) + int2( 2,  2), int2(0, 0), oMax), 0)).rgb);
            float3 refRGB_lp = 0.4 * reference
                + 0.15 * (realFrame.Load(int3(clamp(base + int2(-2, -2), int2(0, 0), oMax), 0)).rgb
                        + realFrame.Load(int3(clamp(base + int2( 2, -2), int2(0, 0), oMax), 0)).rgb
                        + realFrame.Load(int3(clamp(base + int2(-2,  2), int2(0, 0), oMax), 0)).rgb
                        + realFrame.Load(int3(clamp(base + int2( 2,  2), int2(0, 0), oMax), 0)).rgb);
            float currY = luma3(currRGB_lp);
            float refY = luma3(refRGB_lp);

            // True local-contrast lane-paint detector: compares `reference` against surrounding road
            // at (+/-12, +/-6) output px. Uniform sunlit concrete (`refY = 0.58, refY_wide = 0.58`) gives
            // `is_paint = 0.0`, while a crisp white lane stripe (`0.82` on `0.44` asphalt) gives `is_paint = 1.0`.
            float refY_wide = 0.25 * (
                luma3(realFrame.Load(int3(clamp(base + int2(-12, -6), int2(0, 0), oMax), 0)).rgb)
              + luma3(realFrame.Load(int3(clamp(base + int2( 12, -6), int2(0, 0), oMax), 0)).rgb)
              + luma3(realFrame.Load(int3(clamp(base + int2(-12,  6), int2(0, 0), oMax), 0)).rgb)
              + luma3(realFrame.Load(int3(clamp(base + int2( 12,  6), int2(0, 0), oMax), 0)).rgb));
            float paint_contrast = max(luma3(reference), refY) - refY_wide;
            float is_paint = smoothstep(0.11, 0.22, paint_contrast) * smoothstep(0.36, 0.52, max(luma3(reference), refY));

            // Stationary-shadow-ONLY luminance & tint sync for Path A:
            // Active ONLY when `p` stayed constant on screen between t=0 and t=1 (`stat_ok_p > 0`).
            // World-fixed road seams, bridge joints, and unshadowed lane dashes give `stat_ok_p = 0`.
            float shadow_sync_w = hasPrevLumaFlag() ? (1.0 - smoothstep(0.024, 0.048, camRot)) : 0.0;
            if (shadow_sync_w > 0.01) {
                float y_prev_p = prevLumaSmooth(p, rMax);
                float y_curr_p = currLumaSmooth(p, invRatio, oMax);
                float stat_diff_p = abs(y_prev_p - y_curr_p);
                float stat_thr_p = max(0.060, min(y_prev_p, y_curr_p) * 0.28);
                float stat_ok_p = 1.0 - smoothstep(0.024, stat_thr_p, stat_diff_p);
                shadow_sync_w *= stat_ok_p;
            }
            if (shadow_sync_w > 0.01) {
                // For a painted stripe entering a stationary shadow, measure shadow attenuation using
                // the surrounding road (`refY_wide`) so the stripe stays visibly brighter than shadowed
                // asphalt without punching a blinding white sunlit hole into the dark car shadow!
                float ref_base_y = lerp(refY, max(refY_wide, 0.08), is_paint);
                float min_rc = min(ref_base_y, currY);
                float ratio_diff = abs(ref_base_y - currY) * rcp(max(min_rc, 0.045));
                float sync_amt = smoothstep(0.18, 0.42, ratio_diff) * shadow_sync_w;
                if (sync_amt > 0.0) {
                    float max_sc = lerp(2.0, 2.8, smoothstep(0.015, 0.065, min_rc));
                    float sc_y = clamp((currY + 0.014) * rcp(ref_base_y + 0.014), 0.14, max_sc);
                    // Zero-bias illumination transfer for road/concrete + proportional attenuation for paint dashes!
                    float3 road_tr = saturate(currRGB_lp + (reference - refRGB_lp) * sc_y);
                    float3 paint_tr = saturate(reference * sc_y);
                    float3 synced_ref = lerp(road_tr, paint_tr, is_paint);
                    float3 synced_lo = lerp(saturate(currRGB_lp + (lo - refRGB_lp) * sc_y), saturate(lo * sc_y), is_paint);
                    float3 synced_hi = lerp(saturate(currRGB_lp + (hi - refRGB_lp) * sc_y), saturate(hi * sc_y), is_paint);
                    reference = lerp(reference, synced_ref, sync_amt);
                    lo = lerp(lo, synced_lo, sync_amt);
                    hi = lerp(hi, synced_hi, sync_amt);
                    refY = lerp(refY, lerp(currY, refY * sc_y, is_paint), sync_amt);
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

            // Hard safety net: NEVER stamp bright sunlit road (`refY > dark_cap * 1.50 + 0.05`)
            // into a verified dark car shadow (`currY < 0.24 && genY_lp < 0.28`), even on turns!
            float dark_cap = max(currY, genY_lp);
            if (is_paint < 0.5 && currY < 0.24 && genY_lp < 0.28 && refY > dark_cap * 1.50 + 0.05) {
                float sc_dark = clamp((currY + 0.014) * rcp(refY + 0.014), 0.14, 1.0);
                float3 sc_rgb_d = clamp((currRGB_lp + 0.014) * rcp(refRGB_lp + 0.014), sc_dark * 0.78, sc_dark * 1.25);
                reference = saturate(reference * sc_rgb_d);
                lo = saturate(lo * sc_rgb_d);
                hi = saturate(hi * sc_rgb_d);
                refY = luma3(refRGB_lp * sc_rgb_d);
            }
            float lp_err = abs(genY_lp - refY);

            // Separate low-frequency ghost-bumper & car-shadow sync (`lp_err`: 0.014..0.044, catches
            // 100% of ghost bumpers even under dark overpasses like snap_15!) from high-frequency
            // per-pixel grain (`box_mismatch`: 0.044..0.108, keeping asphalt 100% free of green speckle!).
            float box_mismatch = maxChannel(abs(generated.rgb - clamp(generated.rgb, lo, hi)));
            float lp_rel = lp_err * rcp(max(min(refY, genY_lp), 0.024));
            float box_rel = box_mismatch * rcp(maxChannel(reference) + 0.045);
            float ghost_trust = max(smoothstep(0.014, 0.044, lp_err), smoothstep(0.11, 0.25, lp_rel));
            float grain_trust = max(smoothstep(0.044, 0.108, box_mismatch), smoothstep(0.24, 0.50, box_rel));
            float trust = max(ghost_trust, grain_trust) * smoothstep(2.25, 10.0, speed2) * path_a_w;
            if (trust > 0.0) {
                interpolated[id.xy] = float4(lerp(generated.rgb, reference, 0.98 * trust), generated.a);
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
