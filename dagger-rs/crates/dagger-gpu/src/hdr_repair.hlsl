cbuffer Params : register(b0) {
    uint g_w;
    uint g_h;
    uint g_glints;
#ifdef CONTACT_LIGHT
    uint g_motion;
    float2 g_scale;
#endif
};
Texture2D<float4> g_src : register(t0);
RWTexture2D<float4> g_dst : register(u0);
#ifdef CONTACT_LIGHT
Texture2D<float> g_depth : register(t1);
Texture2D<float2> g_vectors : register(t2);
RWTexture2D<unorm float> g_bias : register(u1);
#endif

bool is_finite1(float x) {
    return (asuint(x) & 0x7F800000u) != 0x7F800000u;
}
bool is_finite3(float3 v) {
    return is_finite1(v.x) && is_finite1(v.y) && is_finite1(v.z);
}
bool is_clean1(float x) {
    uint u = asuint(x);
    return u <= 0x477DE800u || u == 0x80000000u;
}
bool is_neg1(float x) {
    uint u = asuint(x);
    return ((u & 0x7F800000u) != 0x7F800000u) && ((u & 0x80000000u) != 0u) && (u != 0x80000000u);
}
float clamp_clean1(float x) {
    uint u = asuint(x);
    // Unsigned order rejects negative numbers and all NaN/Inf encodings.
    return u < 0x7F800000u ? min(x, 65000.0) : 0.0;
}
float3 clamp_clean3(float3 v) {
    return float3(clamp_clean1(v.x), clamp_clean1(v.y), clamp_clean1(v.z));
}
float luma3(float3 v) {
    return dot(v, float3(0.2126, 0.7152, 0.0722));
}

// Only luminance is shared in the basic pass (18x18). Guided contact lighting
// uses a 20x20 shared tile (2px halo) to smooth 1-spp/2x2 RTGI & AO shadow
// grain under vehicles without crossing depth or velocity boundaries.
#ifdef CONTACT_LIGHT
groupshared float lightTile[20][20];
groupshared float3 surfaces[20][20];
groupshared float3 radiance[20][20];
#else
groupshared float lightTile[18][18];
#endif

float neighbourLight(float3 rgb, float light) {
    return is_finite3(rgb) && all(rgb >= 0.0) ? light : -1.0;
}

#ifdef CONTACT_LIGHT
static const float W5[5] = { 0.45, 0.85, 1.0, 0.85, 0.45 };

float3 surfaceAt(int2 p) {
    float z = g_depth.Load(int3(p, 0));
    float2 mv = g_vectors.Load(int3(p, 0)) * g_scale;
    if (!is_finite1(z) || z <= 0.0 || z > 1.0) z = 0.0;
    if (!is_finite1(mv.x) || !is_finite1(mv.y) || any(abs(mv) > float2(g_w, g_h))) mv = 1e6;
    return float3(z, mv);
}

// A residual in linear light and a separate confidence for reconstruction.
// Only samples belonging to this surface (same depth and velocity) can
// contribute colour, preserving tires, trim, paint, and crisp contact edges.
float3 contactLight(uint2 lane, float y, out float bias) {
    uint2 at = lane + 2u;
    float3 c = surfaces[at.y][at.x];
    float3 result = 0.0;
    bias = 0.0;
    [branch] if (c.x > 0.0 && y > 0.000035 && y < 65000.0) {
        float3 rgb = radiance[at.y][at.x];
        float invDepth = rcp(max(c.x, 1e-6));
        float invLight = rcp(y + 0.00035);
        float3 hue = rgb / y;
        float brighter = 0.0, darker = 0.0;
        float chromaVotes = 0.0, continuous = 0.0;
        float boundary = 0.0, support = 0.0, across = 0.0;
        float nearCount = 0.0;
        [unroll] for (int i = 0; i < 4; ++i) {
            int2 d = i == 0 ? int2(1, 0) : (i == 1 ? int2(0, 1) : (i == 2 ? int2(1, 1) : int2(1, -1)));
            float2 pair = 0.0;
            float3 firstChroma = 0.0;
            float pairCount = 0.0;
            [unroll] for (int j = 0; j < 2; ++j) {
                int2 q = int2(at) + (j == 0 ? d : -d);
                float3 n = surfaces[q.y][q.x];
                float luma = lightTile[q.y][q.x];
                float dz = abs(c.x - n.x) * invDepth;
                float2 delta = c.yz - n.yz;
                float speed2 = dot(delta, delta);
                float diff = (luma - y) * invLight;
                bool valid = n.x > 0.0 && luma >= 0.0;
                // Only a velocity discontinuity together with a silhouette
                // can reject history. Camera pans alone cannot trigger it.
                if (valid && dz > 0.025 && speed2 > 1.0 && speed2 < 1e10) {
                    float edge = smoothstep(0.025, 0.13, dz) * smoothstep(1.0, 25.0, speed2)
                        * smoothstep(0.08, 0.5, abs(diff));
                    boundary = max(boundary, edge);
                    support += edge;
                }
                // Never pull asphalt over the wheel. Both sides of a tap
                // must agree on depth and motion. Ignore sharp light changes.
                bool same = valid && dz < 0.025 && speed2 < 2.25 && abs(diff) < 0.86;
                if (same) {
                    float3 sampleRGB = radiance[q.y][q.x];
                    float3 dc = (sampleRGB - hue * luma) * invLight;
                    nearCount += 1.0;
                    pairCount += 1.0;
                    brighter += diff > 0.016 ? 1.0 : 0.0;
                    darker += diff < -0.016 ? 1.0 : 0.0;
                    if (j == 0) firstChroma = dc;
                    else if (dot(firstChroma, dc) > 0.0020) chromaVotes += 1.0;
                }
                pair[j] = same ? diff : 0.0;
            }
            // A monotonic gradient has opposite signs and gets no vote.
            across += pair.x * pair.y > 0.00035 ? 1.0 : 0.0;
            // A continuous narrow line has neighbours matching the
            // centre in both directions. Protect trim and flooring seams.
            continuous += pairCount == 2.0 && max(abs(pair.x), abs(pair.y)) < 0.018 ? 1.0 : 0.0;
        }
        // Daytime shadowed asphalt under vehicles sits around y = 0.04..0.38 in
        // linear HDR; extend the dim envelope so daytime shadows are denoised
        // while sunlit surfaces (y > 0.42) skip the 5x5 pass completely.
        float dim = 1.0 - smoothstep(0.12, 0.42, y);
        [branch] if (dim > 0.0 && nearCount >= 4.0) {
            float3 sum5 = 0.0;
            float wSum = 0.0;
            float varSum = 0.0;
            float2 grad5 = 0.0;
            [unroll] for (int dy = -2; dy <= 2; ++dy) {
                float wy = W5[dy + 2];
                [unroll] for (int dx = -2; dx <= 2; ++dx) {
                    if (dx == 0 && dy == 0) continue;
                    int2 q = int2(at) + int2(dx, dy);
                    float3 n = surfaces[q.y][q.x];
                    float luma = lightTile[q.y][q.x];
                    float dz = abs(c.x - n.x) * invDepth;
                    float2 delta = c.yz - n.yz;
                    float speed2 = dot(delta, delta);
                    float diff = (luma - y) * invLight;
                    bool same = n.x > 0.0 && luma >= 0.0 && dz < 0.025 && speed2 < 3.0 && abs(diff) < 0.85;
                    if (same) {
                        float3 sampleRGB = radiance[q.y][q.x];
                        float3 dc = (sampleRGB - hue * luma) * invLight;
                        float chroma2 = dot(dc, dc);
                        float w = wy * W5[dx + 2] * rcp(1.0 + 3.2 * diff * diff + 1.2 * chroma2);
                        sum5 += sampleRGB * w;
                        wSum += w;
                        varSum += w * diff * diff;
                        grad5 += float2(float(dx), float(dy)) * (diff * w);
                    }
                }
            }
            if (wSum > 2.5) {
                float3 mean = sum5 / wSum;
                float dY = luma3(mean) - y;
                float3 chroma = mean - hue * (y + dY);
                // Combine 3x3 impulse/sign-reversal detection with 5x5 undirected
                // variance (catches 2x2 clumped RTGI/AO noise under cars without
                // blurring directional surface edges or smooth shadow gradients).
                float consensus = smoothstep(2.0, 5.2, max(brighter, darker));
                float impulse = smoothstep(0.4, 2.0, across) * consensus;
                float rms = sqrt(varSum / wSum);
                float dirStrength = length(grad5) / (wSum * 1.6);
                float clump = smoothstep(0.055, 0.22, rms) * (1.0 - smoothstep(0.08, 0.28, dirStrength));
                float grain = max(impulse, clump * 0.85);
                float lineWeight = continuous > 0.0 ? 0.15 : 1.0;
                float gain = clamp(dY / y, -0.58, 0.65) * 0.90 * grain * lineWeight;
                float tint = max(smoothstep(0.8, 3.0, chromaVotes), clump * 0.75) * 0.80 * lineWeight;
                result = dim * (rgb * gain + clamp(chroma, -0.24 * y, 0.24 * y) * tint);
            }
        }
        // A single bad motion vector must not discard the history of a
        // dark surface. Keep most of the history even at strong boundaries.
        bias = boundary * smoothstep(0.65, 2.4, support) * lerp(0.38, 0.22, dim);
    }
    return result;
}
#endif

// A single achromatic spike can survive the visibility pass if it is
// introduced by subsequent lighting. Require all eight neighbours to be
// dim and mutually consistent. Leave connected highlights and edges alone.
float3 limit_glint(int2 p, uint2 lane, float3 c, float y) {
    float lo = min(c.r, min(c.g, c.b));
    float hi = max(c.r, max(c.g, c.b));
    float3 result = c;
#ifdef CONTACT_LIGHT
    uint2 base = lane + 1u;
#else
    uint2 base = lane;
#endif
    [branch] if (y > 0.018 && y < 1.5 && lo > 0.58 * hi &&
                 p.x > 0 && p.y > 0 && p.x + 1 < (int)g_w && p.y + 1 < (int)g_h) {
        float minY = 65000.0, maxY = 0.0;
        float ceiling = min(0.16, y * 0.36);
        // Early exit on ordinary surfaces. Invalid radiance is handled by
        // the repair path, never used to decide the brightness of this pixel.
        [loop] for (uint i = 0u; i < 9u; ++i) {
            if (i == 4u) continue;
            float ny = lightTile[base.y + i / 3u][base.x + i % 3u];
            if (ny < 0.0 || ny >= ceiling) {
                maxY = 65000.0;
                break;
            }
            minY = min(minY, ny);
            maxY = max(maxY, ny);
        }
        if (maxY < ceiling && minY > 0.0008 && maxY - minY < 0.45 * maxY + 0.001) {
            float amount = smoothstep(2.8, 5.0, y / max(maxY, 0.001));
            result *= lerp(1.0, (maxY * 1.35 + 0.001) / y, amount);
        }
    }
    return result;
}

[numthreads(16, 16, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    int2 hi = int2(g_w, g_h) - 1;
    int2 p = int2(id.xy);
    float4 c = g_src.Load(int3(min(p, hi), 0));
    float rawY = luma3(c.rgb);
    // g_glints is uniform for the dispatch. Even lanes in partial edge
    // groups must reach the barrier before any per-pixel early returns.
#ifdef CONTACT_LIGHT
    {
        uint n = lane.y * 16u + lane.x;
        int2 origin = int2(group.xy) * 16;
        // Cooperatively populate the 20x20 shared tile (16x16 group + 2px halo).
        [unroll] for (uint k = 0u; k < 2u; ++k) {
            uint j = n + k * 256u;
            if (j < 400u) {
                uint lx = j % 20u;
                uint ly = j / 20u;
                int2 q = clamp(origin + int2((int)lx - 2, (int)ly - 2), int2(0, 0), hi);
                float3 rgb = g_src.Load(int3(q, 0)).rgb;
                lightTile[ly][lx] = neighbourLight(rgb, luma3(rgb));
                surfaces[ly][lx] = surfaceAt(q);
                radiance[ly][lx] = rgb;
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }
#else
    [branch] if (g_glints != 0u) {
        lightTile[lane.y + 1u][lane.x + 1u] = neighbourLight(c.rgb, rawY);
        uint n = lane.y * 16u + lane.x;
        if (n < 68u) {
            uint x = n < 36u ? n % 18u : (n < 52u ? 0u : 17u);
            uint y = n < 36u ? (n < 18u ? 0u : 17u) : 1u + ((n - 36u) & 15u);
            int2 q = clamp(int2(group.xy) * 16 + int2(x, y) - 1, int2(0, 0), hi);
            float3 rgb = g_src.Load(int3(q, 0)).rgb;
            lightTile[y][x] = neighbourLight(rgb, luma3(rgb));
        }
        GroupMemoryBarrierWithGroupSync();
    }
#endif
    if (id.x >= g_w || id.y >= g_h) return;
    bool clean_all = is_clean1(c.r) && is_clean1(c.g) && is_clean1(c.b) && is_clean1(c.a);
#ifdef CONTACT_LIGHT
    float bias;
    float3 correction = contactLight(lane.xy, clean_all ? rawY : 0.0, bias);
    g_bias[p] = g_motion != 0u ? bias : 0.0;
#endif
    [branch] if (clean_all && rawY >= 0.0025) {
        [branch] if (g_glints != 0u) c.rgb = limit_glint(p, lane.xy, c.rgb, rawY);
#ifdef CONTACT_LIGHT
        c.rgb = clamp(c.rgb + correction, 0.0, 65000.0);
#endif
        g_dst[p] = c;
        return;
    }

    float3 c_clamped = clamp_clean3(c.rgb);
    float c_luma = luma3(c_clamped);
    bool bad_finite = !is_finite3(c.rgb);
    bool neg_r = is_neg1(c.r);
    bool neg_g = is_neg1(c.g);
    bool neg_b = is_neg1(c.b);
    bool bad_neg = neg_r || neg_g || neg_b;

    if (bad_finite || bad_neg) {
        float3 acc = float3(0.0, 0.0, 0.0);
        float valid = 0.0;
        [unroll] for (int dy = -1; dy <= 1; dy++) {
            [unroll] for (int dx = -1; dx <= 1; dx++) {
                if (dx == 0 && dy == 0) continue;
                float3 n = g_src.Load(int3(clamp(p + int2(dx, dy), int2(0, 0), hi), 0)).rgb;
                if (is_finite3(n) && !is_neg1(n.r) && !is_neg1(n.g) && !is_neg1(n.b)) {
                    acc += clamp_clean3(n);
                    valid += 1.0;
                }
            }
        }
        float3 mean_rgb = (valid > 0.0) ? (acc / valid) : c_clamped;
        float3 rgb;
        if (bad_finite) {
            rgb = mean_rgb;
        } else {
            rgb = float3(
                neg_r ? mean_rgb.r : c_clamped.r,
                neg_g ? mean_rgb.g : c_clamped.g,
                neg_b ? mean_rgb.b : c_clamped.b
            );
        }
        float a = is_finite1(c.a) ? clamp_clean1(c.a) : 1.0;
        g_dst[p] = float4(rgb, a);
        return;
    }

    if (c_luma < 0.0025) {
#ifdef CONTACT_LIGHT
        // The isolated black dropout repair below still takes precedence.
        // When it does not apply, keep the filtered very dark sample.
        c_clamped = clamp(c_clamped + correction, 0.0, 65000.0);
#endif
        float3 b_acc = float3(0.0, 0.0, 0.0);
        uint b_cnt = 0u;
        float thresh = max(0.035, c_luma * 16.0);
        uint misses = 0u;
        [loop] for (int dy = -1; dy <= 1; dy++) {
            [loop] for (int dx = -1; dx <= 1; dx++) {
                if (dx == 0 && dy == 0) continue;
                float3 n = g_src.Load(int3(clamp(p + int2(dx, dy), int2(0, 0), hi), 0)).rgb;
                float3 nc = clamp_clean3(n);
                if (is_finite3(n) && luma3(nc) > thresh) {
                    b_acc += nc;
                    b_cnt += 1u;
                } else {
                    misses++;
                }
                if (misses == 2u) {
                    // Seven bright neighbours are now impossible (e.g. a dark wire).
                    g_dst[p] = float4(c_clamped, is_finite1(c.a) ? clamp_clean1(c.a) : 1.0);
                    return;
                }
            }
        }
        if (b_cnt >= 7u) {
            float a = is_finite1(c.a) ? clamp_clean1(c.a) : 1.0;
            g_dst[p] = float4(b_acc / float(b_cnt), a);
            return;
        }
    }

    float a = is_finite1(c.a) ? clamp_clean1(c.a) : 1.0;
    g_dst[p] = float4(c_clamped, a);
}
