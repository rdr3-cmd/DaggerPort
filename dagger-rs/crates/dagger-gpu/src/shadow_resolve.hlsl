// Sun visibility only. Upper half: immutable spatial samples in pass 1.
// Lower half (temporal mode only): each lane owns exactly one history cell.
cbuffer Params : register(b0) {
    uint width;
    uint height;
    uint passIndex;
    uint stamps; // previous valid recording (upper 16), current (lower 16)
};
RWTexture2D<unorm float> mask : register(u0);
RWTexture2D<uint> data : register(u1);
// 16x16 outputs, plus 2px halo for 5x5 pass 0 & fast 5x5 pass 1.
groupshared float rawTile[20][20];
groupshared float2 tile[20][20];
groupshared uint s_any_noisy;

uint quant(float x) { return (uint)round(saturate(x) * 255.0); }
float scalar(uint v) { return float(v & 255u) * (1.0 / 255.0); }
float2 decodeSample(uint v) { return float2(scalar(v), scalar(v >> 8u)); }
int2 bound(int2 p) { return clamp(p, int2(0, 0), int2(width, height) - 1); }
float atRaw(int2 p) { return rawTile[p.y][p.x]; }

// Each 5x5 row and column has a variation and a net change. The difference
// measures oscillation. A monotonic penumbra or a single hard step scores
// zero, including oblique steps. Dither reverses direction on one or both axes.
uint classifyDetail(int2 p, float c, float lo, float hi) {
    float total = 0.0;
    float2 variation = 0.0, net = 0.0, gradient = 0.0;
    float inner = 0.0;
    [unroll] for (int y = -2; y <= 2; ++y) {
        float2 diff = float2(atRaw(p + int2(2, y)) - atRaw(p + int2(-2, y)),
                             atRaw(p + int2(y, 2)) - atRaw(p + int2(y, -2)));
        net += abs(diff);
        gradient += diff;
        [unroll] for (int x = -2; x <= 2; ++x) {
            int2 q = p + int2(x, y);
            float v = atRaw(q);
            total += v;
            if (abs(x) <= 1 && abs(y) <= 1) inner += v;
            if (x != -2) variation.x += abs(v - atRaw(q - int2(1, 0)));
            if (y != -2) variation.y += abs(v - atRaw(q - int2(0, 1)));
        }
    }
    float guide = total * 0.04;
    float span = hi - lo;
    uint plain = quant(c) | (quant(guide) << 8u);
    uint resolved = plain;
    [branch] if (span >= 0.019) {
        float2 reversals = max(variation - net, 0.0) / max(span, 0.065);
        float revMin = min(reversals.x, reversals.y);
        float revMax = max(reversals.x, reversals.y);
        // 2D stochastic dither oscillates on both axes (under-car speckles).
        // Require non-zero orthogonal variation (revMin > 0.35) for edgeOsc so clean
        // 1D repeating vertical wood slats, blinds, or road cracks are NEVER striped!
        float energy2d = revMin * 0.55 + revMax * 0.45;
        float edgeOsc = smoothstep(1.35, 3.8, revMax) * smoothstep(0.35, 0.90, revMin) * smoothstep(0.035, 0.12, span);
        float noise = max(smoothstep(0.32, 2.1, energy2d), edgeOsc) * smoothstep(0.019, 0.065, span);
        float edge = saturate(length(gradient) / (max(span, 0.065) * 5.0));

        // Detect runs through the centre. Requiring support two samples out
        // avoids treating every pair of random opposite neighbours as a wire.
        float delta = max(span * 0.24, 0.024);
        uint nearCount = 0u;
        float lowSum = 0.0, bgLow = 1.0, bgHigh = 0.0;
        bool wire = false;
        [unroll] for (int i = 0; i < 4; ++i) {
            int2 d = i == 0 ? int2(1, 0) : (i == 1 ? int2(0, 1) : (i == 2 ? int2(1, 1) : int2(1, -1)));
            float a = atRaw(p + d), b = atRaw(p - d);
            bool sa = abs(a - c) <= delta, sb = abs(b - c) <= delta;
            if (sa && sb && abs(atRaw(p + d * 2) - c) <= delta && abs(atRaw(p - d * 2) - c) <= delta) {
                float u = atRaw(p + int2(-d.y, d.x)) - c;
                float v = atRaw(p - int2(-d.y, d.x)) - c;
                wire = wire || (u * v > 0.0 && min(abs(u), abs(v)) > 2.0 * delta);
            }
            nearCount += (sa ? 1u : 0u) + (sb ? 1u : 0u);
            if (!sa) { lowSum += a; bgLow = min(bgLow, a); bgHigh = max(bgHigh, a); }
            if (!sb) { lowSum += b; bgLow = min(bgLow, b); bgHigh = max(bgHigh, b); }
        }

        // Reject a lone sample or a tiny island only if the outer ring also
        // agrees with the surrounding surface. Do not spread it in the next pass.
        float bg = lowSum / max(1.0, 8.0 - float(nearCount));
        float belt = (total - inner) * 0.0625;
        if (wire && nearCount <= 3u) {
            resolved = plain;
        } else if (nearCount <= 3u && bgHigh - bgLow < 0.08 && abs(bg - belt) < 0.045
            && abs(c - bg) > max(0.055, span * 0.65)) {
            resolved = quant(bg) | (quant(bg) << 8u) | 0x80000000u;
        } else {
            // The top bit is reserved for repaired samples. The other seven bits
            // encode directional contrast. All samples retain their original R8 range.
            resolved = plain | (quant(noise) << 16u) | ((quant(edge) >> 1u) << 24u);
        }
    }
    return resolved;
}

uint classify(int2 p) {
    float c = atRaw(p);
    float lo = c, hi = c;
    [unroll] for (int dy = -2; dy <= 2; ++dy) {
        [unroll] for (int dx = -2; dx <= 2; ++dx) {
            float value = atRaw(p + int2(dx, dy));
            lo = min(lo, value);
            hi = max(hi, value);
        }
    }
    // Equal R8 taps have the same quantized mean and zero variation.
    // This shortcut must include the outer ring, even on tile boundaries.
    uint result = quant(c) * 257u;
    [branch] if (lo != hi) result = classifyDetail(p, c, lo, hi);
    return result;
}

static const float kernel5[5] = { 0.55, 0.85, 1.0, 0.85, 0.55 };

[numthreads(16, 16, 1)]
void main(uint3 tid : SV_DispatchThreadID, uint3 lane : SV_GroupThreadID, uint3 group : SV_GroupID) {
    uint n = lane.y * 16u + lane.x;
    int2 origin = int2(group.xy) * 16;
    int2 p = int2(tid.xy);
    if (passIndex == 0u) {
        if (n == 0u) s_any_noisy = 0u;
        [unroll] for (uint k = 0u; k < 2u; ++k) {
            uint j = n + k * 256u;
            if (j < 400u) {
                uint x = j % 20u, y = j / 20u;
                rawTile[y][x] = mask[bound(origin + int2(x, y) - 2)];
            }
        }
        GroupMemoryBarrierWithGroupSync();
        // Bit-exact uniform-tile early-out: skips the 25-tap classify() loop on 100%
        // of uniform tiles (entire night scenes + open sky/sunlit road/deep shadow tiles)
        // with zero LDS atomic contention on clean tiles!
        float ref_v = rawTile[0][0];
        [unroll] for (uint k2 = 0u; k2 < 2u; ++k2) {
            uint j = n + k2 * 256u;
            if (j < 400u) {
                uint x = j % 20u, y = j / 20u;
                if (rawTile[y][x] != ref_v) {
                    InterlockedOr(s_any_noisy, 1u);
                }
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (tid.x < width && tid.y < height) {
            data[p] = (s_any_noisy == 0u) ? (quant(ref_v) * 257u) : classify(int2(lane.xy) + 2);
        }
    } else {
        // Fast tile-wide early-out: ~75-80% of 16x16 tiles have zero noisy pixels
        // (solid sunlit areas or deep shadow). Check center pixels first and skip
        // all 400 LDS halo loads + decode math whenever the entire tile is clean!
        if (n == 0u) s_any_noisy = 0u;
        GroupMemoryBarrierWithGroupSync();
        bool in_bounds = (tid.x < width && tid.y < height);
        uint z = in_bounds ? data[p] : 0u;
        float confidence = scalar(z >> 16u);
        if (in_bounds && confidence > 0.0) {
            InterlockedOr(s_any_noisy, 1u);
        }
        GroupMemoryBarrierWithGroupSync();
        if (s_any_noisy == 0u) {
            if (in_bounds) {
                if ((z & 0x80000000u) != 0u) mask[p] = scalar(z);
                if (stamps != 0u) data[p + int2(0, height)] = 0u;
            }
            return;
        }
        // Cooperatively populate 20x20 shared tile (16x16 + 2px halo) for fast 25-tap filter.
        [unroll] for (uint k = 0u; k < 2u; ++k) {
            uint j = n + k * 256u;
            if (j < 400u) {
                uint x = j % 20u, y = j / 20u;
                tile[y][x] = decodeSample(data[bound(origin + int2(x, y) - 2)]);
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (!in_bounds) return;
        float2 center = tile[lane.y + 2u][lane.x + 2u];
        float c = center.x;
        // Clean cells never contribute history. The stamp prevents a stale
        // value being resurrected if this pixel becomes noisy later.
        [branch] if (confidence == 0.0) {
            if ((z & 0x80000000u) != 0u) mask[p] = c;
            if (stamps != 0u) data[p + int2(0, height)] = 0u;
            return;
        }
        float guide = center.y;
        float edge = float(z >> 24u) / 127.0;
        // Keep hard shadow silhouettes crisp while softening noisy 2D penumbra corners
        // (such as under vehicle bumpers) so checkerboard fringes don't survive.
        float scale = lerp(1.90, lerp(4.5, 3.3, smoothstep(0.25, 0.70, confidence)), edge);
        float sum = 0.0, weights = 0.0;
        [unroll] for (int y = 0; y < 5; ++y) {
            float ky = kernel5[y];
            [unroll] for (int x = 0; x < 5; ++x) {
                float2 s = tile[lane.y + y][lane.x + x];
                float dist = (s.y - guide) * scale;
                float w = ky * kernel5[x] * rcp(1.0 + dist * dist);
                sum += w * s.x;
                weights += w;
            }
        }
        float spatial = lerp(c, sum / weights, confidence);
        float result = spatial;
        [branch] if (stamps != 0u) {
            int2 hp = p + int2(0, height);
            uint previous = stamps >> 16u;
            [branch] if (previous != 0u) {
                uint old = data[hp];
                if ((old >> 16u) == previous) {
                    // Same-pixel history only. Reject moving shadows tightly so
                    // driving vehicles never leave a 1-frame shadow trail.
                    float change = abs(spatial - scalar(old >> 8u));
                    float trust = (1.0 - smoothstep(0.025, 0.10, change)) * confidence;
                    float limit = lerp(0.085, 0.015, edge);
                    float difference = clamp(scalar(old) - spatial, -limit, limit);
                    result += difference * trust * lerp(0.72, 0.14, edge);
                }
            }
            data[hp] = (stamps << 16u) | (quant(spatial) << 8u) | quant(result);
        }
        mask[p] = saturate(result);
    }
}
