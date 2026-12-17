// Dagger Unified Vehicle / Tire / Shadow Sync Guard for FSR 3.1 Frame Generation:
// 1. Disoccluded road behind moving vehicles/tires: RK2 reprojection from realFrame
//    with 3x3 neighborhood mismatch check + bi-directional cast-shadow luminance sync
//    (eliminates double bumpers, license plates, and dark-tire/shadow halos on road).
// 2. Moving vehicles, spinning tires, and under-car contact shadows: temporal-envelope
//    anti-shimmer clamp keeps FSR 3.1's interpolated pixels coherent with realFrame so
//    tires and dark contact shadows never fragment, speckle, or boil in motion.
cbuffer Grid : register(b0) {
    uint2 outputSize;
    uint2 renderSize;
    float2 motionScale;
    float2 jitter;
};
Texture2D<float4> realFrame : register(t0);
Texture2D<float> depth : register(t1);
Texture2D<float2> vectors : register(t2);
RWTexture2D<unorm float4> interpolated : register(u0);

float2 motion(int2 p) { return vectors.Load(int3(p, 0)) * motionScale; }
bool inside(int2 p) { return all(p >= 0) && all(p < int2(renderSize)); }
float maxChannel(float3 v) { return max(max(v.x, v.y), v.z); }
float sq(float2 v) { return dot(v, v); }
float luma3(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

bool occluder(int2 p, float z, float2 v, float speed2) {
    if (!inside(p)) return false;
    float d = depth.Load(int3(p, 0));
    if (!(d >= z * 0.94 && d <= 1.0)) return false;
    float2 m = motion(p);
    float rel2 = sq(v - m);
    float m2 = sq(m);
    bool slowerOrDivergent = (m2 < speed2 * 0.48) || (dot(v, m) < 0.35 * speed2);
    return slowerOrDivergent && rel2 > max(6.0, speed2 * 0.25);
}

groupshared float  s_z[16][16];
groupshared float2 s_v[16][16];
groupshared float  s_info[16][16]; // -1.0: Path A occluder; -2.0: Path C fg-near-wall echo; > 20.0: Path B tire; 0.0: clean
groupshared uint   s_tile_work;

[numthreads(16, 16, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    float2 ratio = float2(renderSize) / float2(outputSize);
    float2 invRatio = float2(outputSize) / float2(renderSize);

    // Each 16x16 output tile maps to a compact render-space patch (~10x10 at Balanced).
    // Cooperatively load depth/vectors and run Path-A raymarch + Path-C fg-edge + Path-B
    // probes ONCE per render pixel instead of ~3x redundantly per output pixel.
    int2 pMin = int2(floor((float2(group.xy * 16u) + 0.5) * ratio - jitter));
    int2 pMax = int2(floor((float2(group.xy * 16u + 15u) + 0.5) * ratio - jitter));
    uint2 span = uint2(clamp(pMax - pMin + 1, int2(1, 1), int2(16, 16)));
    uint flat = lane.y * 16u + lane.x;

    if (flat == 0u) {
        s_tile_work = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    uint total = span.x * span.y;
    if (flat < total) {
        uint lx = flat % span.x;
        uint ly = flat / span.x;
        int2 rp = pMin + int2((int)lx, (int)ly);
        float rz = 0.0;
        float2 rv = float2(0.0, 0.0);
        float info = 0.0;
        if (inside(rp)) {
            rz = depth.Load(int3(rp, 0));
            if (rz > 0.00001 && rz <= 1.0) {
                rv = motion(rp);
                float sp2 = sq(rv);
                [branch] if (sp2 > 2.25 && sp2 < 25600.0) {
                    // 8-tap raymarch catches narrow bumpers/taillights even at 18-20 FPS raw.
                    float2 rCenter = float2(rp) + 0.5;
                    [unroll] for (int k = 1; k <= 8; ++k) {
                        float t = 0.02 + 0.1225 * float(k);
                        if (occluder(int2(floor(rCenter + t * rv)), rz, rv, sp2)) {
                            info = -1.0;
                            InterlockedOr(s_tile_work, 1u);
                            break;
                        }
                    }
                } else [branch] if (rz > 0.005 && sp2 <= 2.25
                    && rp.x >= 6 && rp.y >= 6
                    && rp.x + 6 < (int)renderSize.x && rp.y + 6 < (int)renderSize.y)
                {
                    // Path C: Foreground-edge disocclusion echo guard (character hugging wall
                    // or slow vehicle moving across static road/wall). Detects a closer moving
                    // occluder within +/-3..+/-6 render pixels so FSR FG never echoes it onto walls.
                    static const int2 FG_PROBE[8] = {
                        int2(3, 0), int2(-3, 0), int2(0, 3), int2(0, -3),
                        int2(6, 0), int2(-6, 0), int2(0, 6), int2(0, -6)
                    };
                    [unroll] for (int i = 0; i < 8; ++i) {
                        int2 np = rp + FG_PROBE[i];
                        float nd = depth.Load(int3(np, 0));
                        if (nd > rz * 1.022 && nd <= 1.0) {
                            float2 nm = motion(np);
                            if (sq(nm - rv) > 4.0) {
                                info = -2.0;
                                InterlockedOr(s_tile_work, 1u);
                                break;
                            }
                        }
                    }
                }
                if (info == 0.0 && rz > 0.007 && sp2 < 64.0
                    && rp.x >= 2 && rp.y >= 2
                    && rp.x + 2 < (int)renderSize.x && rp.y + 2 < (int)renderSize.y)
                {
                    float max_rel2 = 0.0;
                    static const int2 PROBE[4] = { int2(0, 2), int2(0, -2), int2(2, 0), int2(-2, 0) };
                    [unroll] for (int i = 0; i < 4; ++i) {
                        float2 mv_nb = motion(rp + PROBE[i]);
                        max_rel2 = max(max_rel2, sq(mv_nb - rv));
                    }
                    if (max_rel2 > 20.0) {
                        info = max_rel2;
                        InterlockedOr(s_tile_work, 1u);
                    }
                }
            }
        }
        s_z[ly][lx] = rz;
        s_v[ly][lx] = rv;
        s_info[ly][lx] = info;
    }
    GroupMemoryBarrierWithGroupSync();

    // Tile-wide early-out: ~80-90% of 3440x1440 tiles exit with zero realFrame/UAV traffic.
    if (s_tile_work == 0u) return;
    if (any(id.xy >= outputSize)) return;

    float2 samplePos = (float2(id.xy) + 0.5) * ratio - jitter;
    int2 p = int2(floor(samplePos));
    int2 lp = p - pMin;
    if (lp.x < 0 || lp.y < 0 || lp.x >= (int)span.x || lp.y >= (int)span.y) return;

    float info = s_info[lp.y][lp.x];
    if (info == 0.0) return;

    // --- Path C: Character-Near-Wall & Slow-Car Foreground-Edge Echo Guard ---
    [branch] if (info < -1.5) {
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
        float4 generated = interpolated[id.xy];
        float3 clamped = clamp(generated.rgb, lo, hi);
        float mismatch = maxChannel(abs(generated.rgb - clamped));
        float rel_m = mismatch * rcp(maxChannel(clamped) + 0.055);
        float amt = max(smoothstep(0.022, 0.085, mismatch), smoothstep(0.15, 0.38, rel_m));
        if (amt > 0.0) {
            interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.94 * amt), generated.a);
        }
        return;
    }

    float z = s_z[lp.y][lp.x];
    float2 v = s_v[lp.y][lp.x];
    float speed2 = sq(v);

    // --- Path A: Fast background disoccluded behind vehicles, bumpers & tires ---
    [branch] if (info < 0.0) {
        int2 q = int2(floor(samplePos - 0.5 * v));
        if (inside(q)) {
            float zq = depth.Load(int3(q, 0));
            float2 vq = motion(q);
            if (zq > 0.00001 && zq <= 1.0 && abs(zq - z) < z * 0.35
                && dot(vq, v) > 0.50 * speed2 && sq(vq - v) < 6.0 + 0.18 * speed2) {
                float2 offset = -0.25 * (v + vq);
                int2 r = int2(floor(samplePos + offset));
                if (inside(r)) {
                    float zr = depth.Load(int3(r, 0));
                    float2 vr = motion(r);
                    if (zr > 0.00001 && zr <= 1.0 && abs(zr - z) < z * 0.38
                        && dot(vr, v) > 0.50 * speed2 && sq(vr - vq) < 6.0 + 0.14 * speed2) {
                        float2 uv = float2(id.xy) + offset * invRatio;
                        int2 base = int2(floor(uv));
                        if (all(base >= 1) && all(base + 2 < int2(outputSize))) {
                            float2 f = frac(uv);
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

                            // Bi-directional cast-shadow & under-tire luminance sync:
                            // keeps dark shadow behind bumper/tires dark while preventing
                            // dark shadow/tire halos from bleeding onto sunlit road.
                            float3 curr = realFrame.Load(int3(id.xy, 0)).rgb;
                            float currY = luma3(curr);
                            float refY = luma3(reference);
                            if (refY > currY * 1.45 + 0.03) {
                                float sc = saturate((currY + 0.005) * rcp(refY + 0.005));
                                reference *= sc;
                                lo *= sc;
                                hi *= sc;
                            } else if (currY > refY * 1.45 + 0.03) {
                                float sc = min((currY + 0.005) * rcp(refY + 0.005), 2.2);
                                reference = saturate(reference * sc);
                                lo = saturate(lo * sc);
                                hi = saturate(hi * sc);
                            }

                            float4 generated = interpolated[id.xy];
                            float mismatch = maxChannel(abs(generated.rgb - clamp(generated.rgb, lo, hi)));
                            // Relative + absolute mismatch catches dark nighttime vehicle/bumper
                            // echoes on dark asphalt as cleanly as bright daytime echoes.
                            float rel_m = mismatch * rcp(maxChannel(reference) + 0.05);
                            float trust = max(smoothstep(0.020, 0.080, mismatch), smoothstep(0.14, 0.36, rel_m))
                                        * smoothstep(2.25, 16.0, speed2);
                            if (trust > 0.0) {
                                interpolated[id.xy] = float4(lerp(generated.rgb, reference, 0.98 * trust), generated.a);
                            }
                            return;
                        }
                    }
                }
            }
        }
        return;
    }

    // --- Path B: Tire / Wheel-Arch / Under-Car Shadow Anti-Shimmer Sync ---
    float max_rel2 = info;
    float3 curr = realFrame.Load(int3(id.xy, 0)).rgb;
    float currY = luma3(curr);
    if (currY < 0.24) {
        float2 uv = float2(id.xy) - (0.5 * v) * invRatio;
        int2 center = clamp(int2(round(uv)), int2(1, 1), int2(outputSize) - 2);
        float3 lo = curr;
        float3 hi = curr;
        [unroll] for (int dy = -1; dy <= 1; ++dy) {
            [unroll] for (int dx = -1; dx <= 1; ++dx) {
                float3 s = realFrame.Load(int3(center + int2(dx, dy), 0)).rgb;
                lo = min(lo, s);
                hi = max(hi, s);
            }
        }
        float4 generated = interpolated[id.xy];
        float3 clamped = clamp(generated.rgb, lo, hi);
        float outlier = maxChannel(abs(generated.rgb - clamped));
        float amt = smoothstep(0.03, 0.11, outlier) * smoothstep(20.0, 64.0, max_rel2);
        if (amt > 0.0) {
            interpolated[id.xy] = float4(lerp(generated.rgb, clamped, 0.90 * amt), generated.a);
        }
    }
}
