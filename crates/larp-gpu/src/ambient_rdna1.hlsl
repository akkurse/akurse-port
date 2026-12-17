// Dynamic indirect diffuse light + depth crease AO + indoor volumetric air
// clamp + missed reflection sky-probe clamp for DXR 1.0 GPUs (GTX 16xx / RDNA 1).
//
// Compiled at build time by DXC (`cs_6_6 -O3`) across three grid presets:
// - `fast` (default): CX=32, CY=18 (576 cells), PX=80, PY=45 (3600 probes), KEEP_TAPS=3, AO_N=4
// - `balanced`:       CX=48, CY=28 (1344 cells), PX=112, PY=64 (7168 probes), KEEP_TAPS=3, AO_N=4
// - `high`:           CX=64, CY=36 (2304 cells), PX=160, PY=90 (14400 probes), KEEP_TAPS=5, AO_N=8
//
// `CELLS` is always a multiple of 64 so `gather`'s 8x8 tile loop needs no inner guard.
// `points` layout:
// - `[0 .. POINTS * 3)`: directional first-order SH triplets (R, G, B).
// - `[POINTS * 3 .. POINTS * 4)`: compact `float4(light.rgb, linear_z)` per probe,
//   eliminating 4 scattered depth loads in `raise` and 3x buffer reads in `cap_reflect`/`clear_air`.

#ifdef V2
#define RS "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define RS_ST "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE))"
#define RS_SKY "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE)), UAV(u1), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)"
#define WAVE_ATTR [WaveSize(32)]
#else
#define RS "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define RS_ST "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE))"
#define RS_SKY "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE)), UAV(u1), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)"
#define WAVE_ATTR
#endif

#ifndef CX
#define CX 32
#endif
#ifndef CY
#define CY 18
#endif
#ifndef PX
#define PX 80
#endif
#ifndef PY
#define PY 45
#endif
#ifndef KEEP_TAPS
#define KEEP_TAPS 3
#endif
#ifndef AO_N
#define AO_N 4
#endif

#define CELLS (CX * CY)
#define EXT_IDX (2 * CELLS + 1)
#define SKY_IDX (2 * CELLS + 2)
#ifdef V2
// Additional v2 summary slots in `cells` (total `2 * CELLS + 8` float4s, +80 B):
#define SKY_TOP_IDX (2 * CELLS + 3)    // smoothed sky probe upper hemisphere (RAGE 9 +Z)
#define SKY_BOT_IDX (2 * CELLS + 4)    // smoothed sky probe lower hemisphere (RAGE 9 -Z)
#define HEMI_TOP_IDX (2 * CELLS + 5)   // smoothed upper-screen radiance band
#define HEMI_BOT_IDX (2 * CELLS + 6)   // smoothed lower-screen radiance band
#define BOUNCE_DIR_IDX (2 * CELLS + 7) // smoothed view-space bright bounce dir (xy, strength, valid)
#endif
#define POINTS (PX * PY)
#define AVG_BASE (POINTS * 3)

cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float jump;
    float fresh; float dt;
#ifdef V2
    float shade_lift; float ao_scale; float bounce_scale; float hemi_scale;
    uint frame_idx; uint v2_flags;
#endif
};

Texture2D<float> depth : register(t0);
RWStructuredBuffer<float4> cells : register(u1);
RWStructuredBuffer<float4> points : register(u2);

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
#ifdef V2
float3 sanitize_rgb(float3 v) {
    // IEEE-754 range test rejects NaN, -Inf, +Inf, and negatives with 0 `isSpecialFloat` ops.
    return select((v > 0.0) & (v <= 65408.0), v, 0.0);
}

float3 soft_max3(float3 a, float3 b, float k) {
    float3 h = max(k - abs(a - b), 0.0) * rcp(max(k, 1e-5));
    return max(a, b) + h * h * (0.25 * k);
}
#endif
#ifdef V2_FP16
static const float16_t3 LUMA_H = float16_t3(0.2126h, 0.7152h, 0.0722h);

float16_t3 to_half_rgb(float3 v) {
    return float16_t3(clamp(sanitize_rgb(v), 0.0, 65000.0));
}

float16_t3 norm_tint_h(float3 rgb, float16_t3 fallback) {
    float3 s = sanitize_rgb(rgb);
    float l = dot(s, LUMA);
    if (l <= 1e-5) return fallback;
    float3 t = clamp(s * rcp(l), 0.35, 2.2);
    float tl = max(dot(t, LUMA), 1e-5);
    return float16_t3(t * rcp(tl));
}
#endif

float3 seen_fast(int2 p, int2 max_p, float2 inv_size, float2 proj) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), max_p), 0));
    float z = min(near * rcp(max(d, 1e-7)), 1000.0);
    float2 ndc = (float2(p) + 0.5) * inv_size * 2.0 - 1.0;
    return float3(ndc * proj * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);

[RootSignature(RS)]
WAVE_ATTR
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    if (at.x >= CX || at.y >= CY) return;
    uint w, h;
    radiance.GetDimensions(w, h);
    uint2 max_p = uint2(max(w, 1u) - 1u, max(h, 1u) - 1u);
    float2 cell_scale = float2(w, h) * float2(1.0 / float(CX), 1.0 / float(CY));
    static const float INV_TAPS = 1.0 / float(KEEP_TAPS);
    static const float INV_KNEE = 1.0 / 4.5;
#ifdef V2_FP16
    // Soft-Reinhard (knee 4.5) bounds each tap's luma < 4.5 (channel < 62.4);
    // even 25 taps stay < 1,560 << 65,504 FP16 max.
    float16_t3 sum = float16_t3(0.0h, 0.0h, 0.0h);
    float16_t3 max1_c = float16_t3(0.0h, 0.0h, 0.0h), max2_c = float16_t3(0.0h, 0.0h, 0.0h);
    float16_t max1_l = -1.0h, max2_l = -1.0h;
    uint valid = 0u;
    [unroll]
    for (uint y = 0; y < KEEP_TAPS; y++) {
        [unroll]
        for (uint x = 0; x < KEEP_TAPS; x++) {
            uint2 p = min(uint2((float2(at.xy) + (float2(x, y) + 0.5) * INV_TAPS) * cell_scale), max_p);
            float3 c = radiance[p];
            if (any(isnan(c)) || any(isinf(c))) continue;
            c = max(c, 0.0);
            float lum = dot(c, LUMA);
            float16_t3 comp = float16_t3(min(c * rcp(1.0 + lum * INV_KNEE), 256.0));
            float16_t cl = dot(comp, LUMA_H);
            sum += comp;
            valid += 1u;
            if (cl > max1_l) {
                max2_l = max1_l; max2_c = max1_c;
                max1_l = cl; max1_c = comp;
            } else if (cl > max2_l) {
                max2_l = cl; max2_c = comp;
            }
        }
    }
    float3 now_rgb = 0.0;
    if (valid > 4u) {
        now_rgb = max(float3(sum) - float3(max1_c) - float3(max2_c), 0.0) * rcp(float(valid - 2u));
    } else if (valid > 0u) {
        now_rgb = float3(sum) * rcp(float(valid));
    }
    now_rgb = sanitize_rgb(now_rgb);
#else
    float3 sum = 0.0;
    float3 max1_c = 0.0, max2_c = 0.0;
    float max1_l = -1.0, max2_l = -1.0;
    uint valid = 0u;
    [unroll]
    for (uint y = 0; y < KEEP_TAPS; y++) {
        [unroll]
        for (uint x = 0; x < KEEP_TAPS; x++) {
            uint2 p = min(uint2((float2(at.xy) + (float2(x, y) + 0.5) * INV_TAPS) * cell_scale), max_p);
            float3 c = radiance[p];
            if (any(isnan(c)) || any(isinf(c))) continue;
            c = max(c, 0.0);
            float lum = dot(c, LUMA);
            // Tight soft-Reinhard compression (knee 4.5): keeps normal diffuse
            // surfaces intact while stopping a bright lamp/headlight (50-500+)
            // from dominating the whole cell or flipping scene-wide lighting.
            float3 comp = c * rcp(1.0 + lum * INV_KNEE);
            float cl = dot(comp, LUMA);
            sum += comp;
            valid += 1u;
            if (cl > max1_l) {
                max2_l = max1_l; max2_c = max1_c;
                max1_l = cl; max1_c = comp;
            } else if (cl > max2_l) {
                max2_l = cl; max2_c = comp;
            }
        }
    }
    // Drop the two brightest outlier taps so a single streetlight/glint crossing
    // a sample point cannot pop a cell's radiance (trimmed mean).
    float3 now_rgb = 0.0;
    if (valid > 4u) {
        now_rgb = max(sum - max1_c - max2_c, 0.0) * rcp(float(valid - 2u));
    } else if (valid > 0u) {
        now_rgb = sum * rcp(float(valid));
    }
#endif
    uint idx = at.y * CX + at.x;
    float4 prev = cells[idx];
    bool first = cells[CELLS].a <= 0.002 || any(isnan(prev.rgb)) || any(isinf(prev.rgb));
#ifdef V2
    float cell_follow = clamp(1.0 - exp(-max(dt, 0.0) * (1.0 / 0.12)), 0.01, 0.50);
#else
    float cell_follow = clamp(1.0 - exp(-dt * (1.0 / 0.12)), 0.01, 0.50);
#endif
    float3 smoothed = first ? now_rgb : lerp(prev.rgb, now_rgb, cell_follow);
    float sm_luma = max(dot(smoothed, LUMA), 1e-4);
    cells[idx] = float4(smoothed, log2(sm_luma + 0.02));
}

#ifdef V2
// Exactly 2 waves for numthreads(64, 1, 1) with [WaveSize(32)].
groupshared float4 gs_mean[2];
groupshared float4 gs_top[2];
groupshared float4 gs_bot[2];
groupshared float3 gs_bdir[2];

float3 smooth_band_ema(float4 prev, float3 now_rgb, float alpha, float max_delta) {
    float3 safe_now = clamp(sanitize_rgb(now_rgb), 0.0, 6.0);
    float nl = max(dot(safe_now, LUMA), 1e-4);
    float3 ntint = lerp(safe_now * rcp(nl), float3(1.0, 1.0, 1.0), 0.30);
    bool has_prev = prev.a > 0.0 && !any(isnan(prev.rgb)) && !any(isinf(prev.rgb));
    if (!has_prev) return ntint * nl;
    float3 prgb = sanitize_rgb(prev.rgb);
    float pl = max(dot(prgb, LUMA), 1e-4);
    float log_p = log2(pl);
    float log_n = clamp(lerp(log_p, log2(nl), alpha), log_p - max_delta, log_p + max_delta);
    float3 ptint = prgb * rcp(pl);
    return sanitize_rgb(lerp(ptint, ntint, alpha * 0.5) * exp2(log_n));
}

[RootSignature(RS)]
WAVE_ATTR
[numthreads(64, 1, 1)]
void mean(uint tid : SV_GroupIndex) {
    float4 was_raw = cells[CELLS];
    bool has_was = was_raw.a > 0.002 && !any(isnan(was_raw.rgb)) && !any(isinf(was_raw.rgb));
    float prev_luma = has_was ? max(dot(was_raw.rgb, LUMA), 0.005) : 0.0;
    float cell_cap = has_was ? (prev_luma * 2.5 + 0.35) : 4.5;
    float3 sum_rgb = 0.0;
    float sum_log = 0.0;
    float3 sum_top = 0.0, sum_bot = 0.0;
    float w_top = 0.0, w_bot = 0.0;
    float2 sum_dir = 0.0;
    float w_dir = 0.0;
    static const float INV_CX = 1.0 / float(CX);
    static const float INV_CY = 1.0 / float(CY);
    for (uint i = tid; i < CELLS; i += 64) {
        float4 cell = cells[i];
        float3 c = sanitize_rgb(cell.rgb);
        float cl = dot(c, LUMA);
        if (cl > cell_cap && cl > 1e-5) {
            c *= cell_cap * rcp(cl);
            cl = cell_cap;
        }
        sum_rgb += c;
        float lg = (isnan(cell.w) || isinf(cell.w)) ? log2(0.02) : clamp(cell.w, log2(0.02), log2(4.52));
        sum_log += lg;
        uint cy = i / CX;
        uint cx = i - cy * CX;
        float fx = (float(cx) + 0.5) * INV_CX;
        float fy = (float(cy) + 0.5) * INV_CY;
        // Upper screen (fy -> 0) tracks sky/ceiling radiance; lower (fy -> 1) tracks ground bounce.
        float wt = saturate((0.55 - fy) * 2.5);
        float wb = saturate((fy - 0.45) * 2.5);
        sum_top += c * wt; w_top += wt;
        sum_bot += c * wb; w_bot += wb;
        // View-space direction (+X right, +Y up matching `seen_fast`).
        float2 dxy = float2(fx - 0.5, 0.5 - fy) * 2.0;
        sum_dir += dxy * cl;
        w_dir += cl;
    }
    float4 wm = WaveActiveSum(float4(sum_rgb, sum_log));
    float4 wtv = WaveActiveSum(float4(sum_top, w_top));
    float4 wbv = WaveActiveSum(float4(sum_bot, w_bot));
    float3 wdv = WaveActiveSum(float3(sum_dir, w_dir));
    uint wave_idx = tid >> 5u;
    if (WaveIsFirstLane()) {
        gs_mean[wave_idx] = wm;
        gs_top[wave_idx] = wtv;
        gs_bot[wave_idx] = wbv;
        gs_bdir[wave_idx] = wdv;
    }
    GroupMemoryBarrierWithGroupSync();
    if (tid == 0) {
        float4 total = gs_mean[0] + gs_mean[1];
        float4 top_t = gs_top[0] + gs_top[1];
        float4 bot_t = gs_bot[0] + gs_bot[1];
        float3 dir_t = gs_bdir[0] + gs_bdir[1];
        static const float INV_CELLS = 1.0 / float(CELLS);
        float3 avg_rgb = sanitize_rgb(total.rgb * INV_CELLS);
        float avg_luma = max(dot(avg_rgb, LUMA), 1e-4);
        float geo_luma = max(exp2(total.w * INV_CELLS) - 0.02, 1e-4);
        float target_luma = clamp(lerp(avg_luma, geo_luma, 0.70), 0.002, 6.0);
        float3 tint = lerp(avg_rgb * rcp(avg_luma), float3(1.0, 1.0, 1.0), 0.35);
        float3 now = tint * target_luma;
        float safe_dt = (isnan(dt) || isinf(dt)) ? 0.033 : clamp(dt, 0.0, 1.0);
        float safe_follow = (isnan(follow) || isinf(follow)) ? 0.04 : clamp(follow, 0.001, 1.0);
        float max_delta = max(safe_dt * 1.5, 0.015);
        if (!has_was) {
            cells[CELLS] = float4(now, 0.01);
        } else {
            float log_was = log2(max(dot(was_raw.rgb, LUMA), 1e-4));
            float log_next = clamp(lerp(log_was, log2(target_luma), safe_follow), log_was - max_delta, log_was + max_delta);
            float3 prev_tint = was_raw.rgb * rcp(max(dot(was_raw.rgb, LUMA), 1e-4));
            float3 next_tint = lerp(prev_tint, tint, safe_follow * 0.5);
            cells[CELLS] = float4(sanitize_rgb(next_tint * exp2(log_next)), min(was_raw.a + safe_dt, 1000.0));
        }
        float3 now_top = top_t.w > 1e-4 ? (top_t.rgb * rcp(top_t.w)) : now;
        float3 now_bot = bot_t.w > 1e-4 ? (bot_t.rgb * rcp(bot_t.w)) : now;
        cells[HEMI_TOP_IDX] = float4(smooth_band_ema(cells[HEMI_TOP_IDX], now_top, safe_follow * 0.75, max_delta), 1.0);
        cells[HEMI_BOT_IDX] = float4(smooth_band_ema(cells[HEMI_BOT_IDX], now_bot, safe_follow * 0.75, max_delta), 1.0);
        float2 raw_dir = dir_t.z > 1e-4 ? (dir_t.xy * rcp(dir_t.z)) : float2(0.0, 0.0);
        float dlen = length(raw_dir);
        float2 ndir = dlen > 1e-4 ? (raw_dir * rcp(dlen)) : float2(0.0, 0.0);
        float dstr = saturate(dlen * 1.6);
        float4 pdir = cells[BOUNCE_DIR_IDX];
        bool has_pdir = pdir.w > 0.0 && !any(isnan(pdir.xyz)) && !any(isinf(pdir.xyz));
        if (has_pdir) {
            float2 blended = lerp(pdir.xy * pdir.z, ndir * dstr, safe_follow * 0.5);
            float bl = length(blended);
            ndir = bl > 1e-4 ? (blended * rcp(bl)) : float2(0.0, 0.0);
            dstr = saturate(bl);
        }
        cells[BOUNCE_DIR_IDX] = float4(ndir, dstr, 1.0);
    }
}
#else
// Up to 16 waves for numthreads(64, 1, 1) across all SM 6.6 wave sizes (4..=64).
groupshared float4 gs_mean[16];

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void mean(uint tid : SV_GroupIndex) {
    float4 was_raw = cells[CELLS];
    bool has_was = was_raw.a > 0.002 && !any(isnan(was_raw.rgb)) && !any(isinf(was_raw.rgb));
    float prev_luma = has_was ? max(dot(was_raw.rgb, LUMA), 0.005) : 0.0;
    float cell_cap = has_was ? (prev_luma * 2.5 + 0.35) : 4.5;
    float3 sum_rgb = 0.0;
    float sum_log = 0.0;
    for (uint i = tid; i < CELLS; i += 64) {
        float4 cell = cells[i];
        float3 c = (any(isnan(cell.rgb)) || any(isinf(cell.rgb))) ? 0.0 : max(cell.rgb, 0.0);
        float cl = dot(c, LUMA);
        if (cl > cell_cap && cl > 1e-5) {
            c *= cell_cap * rcp(cl);
        }
        sum_rgb += c;
        float lg = (isnan(cell.w) || isinf(cell.w)) ? log2(0.02) : clamp(cell.w, log2(0.02), log2(4.52));
        sum_log += lg;
    }
    float4 wsum = WaveActiveSum(float4(sum_rgb, sum_log));
    uint wave_size = WaveGetLaneCount();
    uint wave_idx = tid / wave_size;
    if (WaveIsFirstLane()) {
        gs_mean[wave_idx] = wsum;
    }
    GroupMemoryBarrierWithGroupSync();
    if (tid == 0) {
        uint wave_count = max(64u / wave_size, 1u);
        float4 total = 0.0;
        for (uint w = 0; w < wave_count; w++) {
            total += gs_mean[w];
        }
        static const float INV_CELLS = 1.0 / float(CELLS);
        float3 avg_rgb = total.rgb * INV_CELLS;
        float avg_luma = max(dot(avg_rgb, LUMA), 1e-4);
        // Geometric mean luminance: immune to small bright light sources (headlights,
        // streetlamps, sun disc) entering or moving across the screen.
        float geo_luma = max(exp2(total.w * INV_CELLS) - 0.02, 1e-4);
        float target_luma = clamp(lerp(avg_luma, geo_luma, 0.70), 0.002, 6.0);
        // Soften chromaticity toward neutral so one colored lamp never shifts world tint.
        float3 tint = lerp(avg_rgb * rcp(avg_luma), float3(1.0, 1.0, 1.0), 0.35);
        float3 now = tint * target_luma;
        if (!has_was) {
            cells[CELLS] = float4(now, 0.01);
        } else {
            float log_was = log2(max(dot(was_raw.rgb, LUMA), 1e-4));
            float log_now = log2(target_luma);
            float log_next = lerp(log_was, log_now, follow);
            // Smooth rate limit (~1.5 stops/sec max): prevents sudden world-wide
            // flashes when panning past a light source, while still adapting within
            // ~0.5-0.8 s when genuinely walking between outdoors and an interior.
            float max_delta = max(dt * 1.5, 0.015);
            log_next = clamp(log_next, log_was - max_delta, log_was + max_delta);
            float next_luma = exp2(log_next);
            float3 prev_tint = was_raw.rgb * rcp(max(dot(was_raw.rgb, LUMA), 1e-4));
            float3 next_tint = lerp(prev_tint, tint, follow * 0.5);
            cells[CELLS] = float4(next_tint * next_luma, min(was_raw.a + dt, 1000.0));
        }
    }
}
#endif
#endif

#ifdef PLACE
[RootSignature(RS)]
WAVE_ATTR
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    if (at.x >= CX || at.y >= CY) return;
    float2 size = float2(width, height);
    int2 max_p = int2(max(width, 1u) - 1u, max(height, 1u) - 1u);
    float2 inv_size = rcp(size);
    float2 proj = float2(tan_y * size.x * inv_size.y, -tan_y);
    int2 sample_p = int2((float2(at.xy) + 0.5) * size * float2(1.0 / float(CX), 1.0 / float(CY)));
    float3 p = seen_fast(sample_p, max_p, inv_size, proj);
    // Cap solid-angle weight at 36 (6 m) so bright gaps/lamps at medium-far
    // distance cannot overwhelm nearby walls or pop shaded probes.
    float area_w = min(p.z * p.z, 36.0);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, area_w);
}
#endif

#ifdef GATHER
groupshared float4 gs_pos[64];
#ifdef V2
// Normalized by `inv_lit_cap` (clamped <= 16.0); 8-byte aligned float16_t4 avoids
// 6-byte TGSM stride stalls while cutting radiance LDS footprint by 33%.
groupshared float16_t4 gs_lit[64];

[RootSignature(RS)]
WAVE_ATTR
[numthreads(8, 8, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint gid : SV_GroupIndex) {
    bool inside = at.x < PX && at.y < PY;
    float2 size = float2(max(width, 1u), max(height, 1u));
    int2 max_p = int2(max(width, 1u) - 1u, max(height, 1u) - 1u);
    float2 inv_size = rcp(size);
    float2 proj = float2(tan_y * size.x * inv_size.y, -tan_y);
    uint2 clamped = min(at.xy, uint2(PX - 1, PY - 1));
    int2 sample_p = int2((float2(clamped) + 0.5) * size * float2(1.0 / float(PX), 1.0 / float(PY)));
    float3 p = seen_fast(sample_p, max_p, inv_size, proj);
    bool all_sky = WaveActiveAllTrue(p.z >= 999.0);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float r2_q = 0.25 * r2;
    float3 room_col = sanitize_rgb(cells[CELLS].rgb);
    float room_luma = max(dot(room_col, LUMA), 0.005);
    float lit_cap = room_luma * 2.5 + 0.25;
    float inv_lit_cap = rcp(max(lit_cap, 1e-4));
    float whole = 0.0;
    float3 toward = 0.0, light = 0.0, red = 0.0, green = 0.0, blue = 0.0;
    for (uint base = 0; base < CELLS; base += 64) {
        uint idx = base + gid;
        float4 cp = cells[CELLS + 1 + idx];
        // Pre-scale `area_w` (<= 36) into [0, 1] so `w_f = cp.w * r2 / (dd + r2) <= 1.0`.
        gs_pos[gid] = float4(cp.xyz, clamp(cp.w, 0.0, 36.0) * (1.0 / 36.0));
        float3 lit = sanitize_rgb(cells[idx].rgb);
        float ll = dot(lit, LUMA);
        if (ll > lit_cap && ll > 1e-5) {
            lit *= lit_cap * rcp(ll);
        }
        gs_lit[gid] = float16_t4(float16_t3(min(lit * inv_lit_cap, 16.0)), 0.0h);
        GroupMemoryBarrierWithGroupSync();
        if (!all_sky) {
            // Per-tile FP16 accumulators: worst case 64 * 1.0 * 16.0 = 1,024 << 65,504.
            // Flushed into FP32 outer accumulators each tile (overflow-proof on `high`).
            float16_t t_whole = 0.0h;
            float16_t3 t_toward = float16_t3(0.0h, 0.0h, 0.0h);
            float16_t3 t_light = float16_t3(0.0h, 0.0h, 0.0h);
            float16_t3 t_red = float16_t3(0.0h, 0.0h, 0.0h);
            float16_t3 t_green = float16_t3(0.0h, 0.0h, 0.0h);
            float16_t3 t_blue = float16_t3(0.0h, 0.0h, 0.0h);
            [unroll(4)]
            for (uint j = 0; j < 64; j++) {
                float4 c = gs_pos[j];
                float16_t3 L = gs_lit[j].xyz;
                float3 d = c.xyz - p;
                float dd = dot(d, d);
                float w_f = (c.w * r2) * rcp(dd + r2);
                float16_t w = float16_t(w_f);
                float16_t3 wdir = float16_t3((w_f * rsqrt(dd + r2_q)) * d);
                t_whole += w;
                t_toward += wdir;
                t_light += w * L;
                t_red += L.r * wdir;
                t_green += L.g * wdir;
                t_blue += L.b * wdir;
            }
            whole += float(t_whole);
            toward += float3(t_toward);
            light += float3(t_light);
            red += float3(t_red);
            green += float3(t_green);
            blue += float3(t_blue);
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (!inside) return;
    uint pidx = at.y * PX + at.x;
    uint at0 = pidx * 3;
    if (all_sky || whole <= 1e-4) {
        points[at0] = float4(0.0, 0.0, 0.0, room_col.r);
        points[at0 + 1] = float4(0.0, 0.0, 0.0, room_col.g);
        points[at0 + 2] = float4(0.0, 0.0, 0.0, room_col.b);
        points[AVG_BASE + pidx] = float4(room_col, p.z);
        return;
    }
    float inv = rcp(whole);
    float inv_l = inv * lit_cap;
    light = sanitize_rgb(light * inv_l);
    toward *= inv;
    points[at0] = float4(red * inv_l - light.r * toward, light.r);
    points[at0 + 1] = float4(green * inv_l - light.g * toward, light.g);
    points[at0 + 2] = float4(blue * inv_l - light.b * toward, light.b);
    points[AVG_BASE + pidx] = float4(light, p.z);
}
#else
groupshared float3 gs_lit[64];

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint gid : SV_GroupIndex) {
    bool inside = at.x < PX && at.y < PY;
    float2 size = float2(width, height);
    int2 max_p = int2(max(width, 1u) - 1u, max(height, 1u) - 1u);
    float2 inv_size = rcp(size);
    float2 proj = float2(tan_y * size.x * inv_size.y, -tan_y);
    uint2 clamped = min(at.xy, uint2(PX - 1, PY - 1));
    int2 sample_p = int2((float2(clamped) + 0.5) * size * float2(1.0 / float(PX), 1.0 / float(PY)));
    float3 p = seen_fast(sample_p, max_p, inv_size, proj);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float r2_q = 0.25 * r2;
    float room_luma = max(dot(cells[CELLS].rgb, LUMA), 0.005);
    float lit_cap = room_luma * 2.5 + 0.25;
    float whole = 0.0;
    float3 toward = 0.0, light = 0.0, red = 0.0, green = 0.0, blue = 0.0;
    for (uint base = 0; base < CELLS; base += 64) {
        uint idx = base + gid;
        gs_pos[gid] = cells[CELLS + 1 + idx];
        float3 lit = cells[idx].rgb;
        float ll = dot(lit, LUMA);
        if (ll > lit_cap && ll > 1e-5) {
            lit *= lit_cap * rcp(ll);
        }
        gs_lit[gid] = lit;
        GroupMemoryBarrierWithGroupSync();
        [unroll(4)]
        for (uint j = 0; j < 64; j++) {
            float4 c = gs_pos[j];
            float3 L = gs_lit[j];
            float3 d = c.xyz - p;
            float dd = dot(d, d);
            float w = c.w * rcp(dd + r2);
            float3 wdir = (w * rsqrt(dd + r2_q)) * d;
            whole += w;
            toward += wdir;
            light += w * L;
            red += L.r * wdir;
            green += L.g * wdir;
            blue += L.b * wdir;
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (!inside) return;
    float inv = rcp(max(whole, 1e-6));
    light *= inv;
    toward *= inv;
    uint pidx = at.y * PX + at.x;
    uint at0 = pidx * 3;
    points[at0] = float4(red * inv - light.r * toward, light.r);
    points[at0 + 1] = float4(green * inv - light.g * toward, light.g);
    points[at0 + 2] = float4(blue * inv - light.b * toward, light.b);
    points[AVG_BASE + pidx] = float4(light, p.z);
}
#endif
#endif

#if defined(REFLECT) || defined(RAISE) || defined(AIR) || defined(TALLY_EXT)
// Continuous [0, 1] desaturation weight for extreme RT-off probe/reflection/air
// chroma garbage (neon magenta/violet/green/cyan/lime). Uses only smoothstep
// (never hard binary cutoffs, and callers never zero finite luminance) so
// shaded blue-sky surfaces, red-brick + sky bounce, and foliage cannot snap
// or flicker into dark neutral blotches on temporal resolve noise.
#if defined(V2)
float16_t probe_garbage_weight_h(float3 c, float hi) {
    float vis = smoothstep(0.02, 0.14, hi);
    if (vis <= 0.0) return 0.0h;
    // Normalize by `hi` in FP32 so `cn` lies in [0, 1] without FP16 overflow.
    float16_t3 cn = float16_t3(c * rcp(max(hi, 1e-6)));
    float16_t eps = float16_t(1e-4);
    float16_t min_rb = min(cn.r, cn.b);
    float16_t max_rb = max(cn.r, cn.b);
    float16_t min_gb = min(cn.g, cn.b);
    float16_t min_rg = min(cn.r, cn.g);
    float16_t mag = (1.0h - smoothstep(0.12h, 0.38h, cn.g * rcp(max(min_rb, eps))))
                  * float16_t(smoothstep(0.02, 0.12, min(c.r, c.b)));
    float16_t vio = smoothstep(7.5h, 14.0h, cn.b * rcp(max(cn.g, eps)))
                  * smoothstep(3.0h, 6.0h, cn.b * rcp(max(cn.r, eps)));
    float16_t grn = smoothstep(2.2h, 3.8h, cn.g * rcp(max(max_rb, eps)));
    float16_t cyn = (1.0h - smoothstep(0.03h, 0.12h, cn.r * rcp(max(min_gb, eps))))
                  * smoothstep(0.88h, 1.0h, cn.g * rcp(max(cn.b, eps)))
                  * float16_t(smoothstep(0.08, 0.25, hi));
    float16_t lim = (1.0h - smoothstep(0.02h, 0.10h, cn.b * rcp(max(min_rg, eps))))
                  * smoothstep(0.92h, 1.0h, cn.g * rcp(max(cn.r, eps)))
                  * float16_t(smoothstep(0.12, 0.35, hi));
    float16_t w = max(mag, max(vio, max(grn, max(cyn, lim))));
    return saturate(w * float16_t(vis));
}
#else
float probe_garbage_weight(float3 c, float hi) {
    float vis = smoothstep(0.02, 0.14, hi);
    if (vis <= 0.0) return 0.0;
    float min_rb = min(c.r, c.b);
    float max_rb = max(c.r, c.b);
    float min_gb = min(c.g, c.b);
    float min_rg = min(c.r, c.g);
    // 1. Extreme magenta/purple (G almost absent while both R and B are strong).
    float mag = (1.0 - smoothstep(0.12, 0.38, c.g * rcp(max(min_rb, 1e-6))))
              * smoothstep(0.02, 0.12, min_rb);
    // 2. Extreme electric-violet/blue far beyond clear Rayleigh blue sky in shade.
    float vio = smoothstep(7.5, 14.0, c.b * rcp(max(c.g, 1e-6)))
              * smoothstep(3.0, 6.0, c.b * rcp(max(c.r, 1e-6)));
    // 3. Extreme neon green beyond natural foliage bounce.
    float grn = smoothstep(2.2, 3.8, c.g * rcp(max(max_rb, 1e-6)));
    // 4. Extreme neon cyan (R almost absent while G ~ B).
    float cyn = (1.0 - smoothstep(0.03, 0.12, c.r * rcp(max(min_gb, 1e-6))))
              * smoothstep(0.88, 1.0, c.g * rcp(max(c.b, 1e-6)))
              * smoothstep(0.08, 0.25, hi);
    // 5. Extreme neon lime (B almost absent while G ~ R).
    float lim = (1.0 - smoothstep(0.02, 0.10, c.b * rcp(max(min_rg, 1e-6))))
              * smoothstep(0.92, 1.0, c.g * rcp(max(c.r, 1e-6)))
              * smoothstep(0.12, 0.35, hi);
    float w = max(mag, max(vio, max(grn, max(cyn, lim))));
    return saturate(w * vis);
}
#endif
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);

[RootSignature(RS)]
WAVE_ATTR
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    float3 raw = scattered[at];
    if (any(isnan(raw)) || any(isinf(raw))) {
        scattered[at] = 0.0;
        return;
    }
    float3 c = max(raw, 0.0);
    float hi = max(c.r, max(c.g, c.b));
    if (hi <= 1e-6) return;
#ifdef V2
    float bad = float(probe_garbage_weight_h(c, hi));
#else
    float bad = probe_garbage_weight(c, hi);
#endif
    bool changed = false;
    if (bad > 0.0) {
        float l = dot(c, LUMA);
        c = lerp(c, float3(l, l, l), bad);
        changed = true;
    }
    uint2 q = min(uint2((float2(at.xy) + 0.5) * rcp(float2(w, h)) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    float3 seen_there = points[AVG_BASE + q.y * PX + q.x].rgb;
    float far = float(at.z) * rcp(float(d));
    float room_luma = dot(cells[CELLS].rgb, LUMA);
    float local_luma = dot(seen_there, LUMA);
    float base_luma = lerp(min(room_luma, local_luma), local_luma, far);
    float cap = air * base_luma;
    float has = dot(c, LUMA);
    if (has > cap && has > 1e-6) {
        c *= cap * rcp(has);
        changed = true;
    }
    if (changed) {
        scattered[at] = c;
    }
}
#endif

#ifdef REFLECT
RWTexture2D<float4> mirror : register(u0);

#ifdef V2
// 10x10 neighborhood luma tile (8x8 group + 1-px halo), padded stride 11, float16_t (220 B).
// Enables 1-px isolated firefly/stipple clamping with zero redundant neighbor `dot` ops.
groupshared float16_t gs_ref[10][11];

[RootSignature(RS)]
WAVE_ATTR
[numthreads(8, 8, 1)]
void cap_reflect(uint3 at : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID, uint3 gid_grp : SV_GroupID, uint gi : SV_GroupIndex) {
    if (width == 0u || height == 0u) return;
    int2 max_p = int2(width - 1u, height - 1u);
    int2 origin = int2(gid_grp.xy) * 8 - int2(1, 1);
    [unroll]
    for (uint s = 0u; s < 2u; s++) {
        uint lin = gi + s * 64u;
        if (lin < 100u) {
            uint ry = lin / 10u;
            uint rx = lin - ry * 10u;
            int2 sp = clamp(origin + int2(rx, ry), int2(0, 0), max_p);
            float3 raw = mirror[sp].rgb;
            float l = dot(sanitize_rgb(raw), LUMA);
            gs_ref[ry][rx] = float16_t(min(l, 65000.0));
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (at.x >= width || at.y >= height) return;
    float4 c = mirror[at.xy];
    bool bad_num = any(isnan(c.rgb)) || any(isinf(c.rgb));
    float3 rgb = bad_num ? 0.0 : max(c.rgb, 0.0);
    float hi = max(rgb.r, max(rgb.g, rgb.b));
    if (!bad_num && hi <= 1e-6) return;
    float2 g = (float2(at.xy) + 0.5) * rcp(float2(width, height)) * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    int2 max_q = int2(PX - 1, PY - 1);
    int2 q00 = clamp(g0, int2(0, 0), max_q);
    int2 q10 = clamp(g0 + int2(1, 0), int2(0, 0), max_q);
    int2 q01 = clamp(g0 + int2(0, 1), int2(0, 0), max_q);
    int2 q11 = clamp(g0 + int2(1, 1), int2(0, 0), max_q);
    float3 top_c = lerp(points[AVG_BASE + q00.y * PX + q00.x].rgb, points[AVG_BASE + q10.y * PX + q10.x].rgb, f.x);
    float3 bot_c = lerp(points[AVG_BASE + q01.y * PX + q01.x].rgb, points[AVG_BASE + q11.y * PX + q11.x].rgb, f.x);
    float3 local_c = sanitize_rgb(lerp(top_c, bot_c, f.y));
    float3 room_col = sanitize_rgb(cells[CELLS].rgb);
    float3 all = lerp(local_c, room_col, 0.20) * level;
    if (bad_num) {
        mirror[at.xy] = float4(all, c.a);
        return;
    }
    float bad = float(probe_garbage_weight_h(rgb, hi));
    bool changed = false;
    if (bad > 0.0) {
        rgb = lerp(rgb, all, bad);
        changed = true;
    }
    float cap_base = max(dot(all, LUMA) * most, 1e-6);
    float has = dot(rgb, LUMA);
    // 1. Soft 1-px isolated firefly/stipple clamp (5-tap cross from LDS): removes
    // single-pixel reflection speckle without blurring highlights >= 2 px wide.
    uint lx = gtid.x + 1u;
    uint ly = gtid.y + 1u;
    float16_t ll = gs_ref[ly][lx - 1u];
    float16_t lr = gs_ref[ly][lx + 1u];
    float16_t lu = gs_ref[ly - 1u][lx];
    float16_t ld = gs_ref[ly + 1u][lx];
    float16_t nb_max = max(max(ll, lr), max(lu, ld));
    float16_t nb_avg = (ll + lr + lu + ld - nb_max) * float16_t(0.3333333h);
    float spike_cap = max(float(nb_max) * 1.45, float(nb_avg) * 2.25) + 0.08 * cap_base;
    if (has > spike_cap && has > 1e-5) {
        float sw = smoothstep(1.0, 2.5, has * rcp(max(spike_cap, 1e-5)));
        float target_l = lerp(has, spike_cap, sw * 0.85);
        rgb *= target_l * rcp(has);
        has = target_l;
        changed = true;
    }
    // 2. Shade-aware specular ambient occlusion: darkens reflection cap on deeply
    // shaded surfaces (under overhangs/in shadow) without touching open metallic sheen.
    // Note `mirror` is typically R11G11B10_FLOAT (no alpha channel), so `c.a` is never
    // read as roughness; local-to-environment probe ratio serves as the occlusion proxy.
    float local_l = dot(local_c, LUMA);
    float room_l = max(dot(room_col, LUMA), 1e-4);
    float4 sky_raw = cells[SKY_IDX];
    float sky_ref_l = (sky_raw.a > 0.0) ? min(dot(sanitize_rgb(sky_raw.rgb), LUMA), 8.0) : 0.0;
    float4 ext_raw = cells[EXT_IDX];
    float ext_ref_l = (ext_raw.y > 0.0 && !isnan(ext_raw.z) && !isinf(ext_raw.z)) ? clamp(ext_raw.z, 0.0, 8.0) : 0.0;
    float env_ref = max(room_l, max(sky_ref_l * 0.35, ext_ref_l * 0.50));
    float shade_vis = saturate(local_l * rcp(max(env_ref, 1e-4)));
    float spec_ao = lerp(1.0, lerp(0.52, 1.0, smoothstep(0.12, 0.90, shade_vis)), saturate(ao_scale));
    float cap = max(cap_base * spec_ao, 1e-6);
    // 3. C1 soft-knee Reinhard shoulder starting at 0.65 * cap: preserves crisp
    // Fresnel rolloff gradients instead of flat hard-clipping bright metal patches.
    float knee = cap * 0.65;
    if (has > knee && has > 1e-6) {
        float over = has - knee;
        float headroom = max(cap - knee, 1e-6);
        float mapped = knee + (over * headroom) * rcp(over + headroom);
        rgb *= mapped * rcp(has);
        changed = true;
    }
    if (changed) {
        mirror[at.xy] = float4(sanitize_rgb(rgb), c.a);
    }
}
#else
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void cap_reflect(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float4 c = mirror[at.xy];
    bool bad_num = any(isnan(c.rgb)) || any(isinf(c.rgb));
    float3 rgb = bad_num ? 0.0 : max(c.rgb, 0.0);
    float hi = max(rgb.r, max(rgb.g, rgb.b));
    if (!bad_num && hi <= 1e-6) return;
    float2 g = (float2(at.xy) + 0.5) * rcp(float2(width, height)) * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    int2 max_q = int2(PX - 1, PY - 1);
    int2 q00 = clamp(g0, int2(0, 0), max_q);
    int2 q10 = clamp(g0 + int2(1, 0), int2(0, 0), max_q);
    int2 q01 = clamp(g0 + int2(0, 1), int2(0, 0), max_q);
    int2 q11 = clamp(g0 + int2(1, 1), int2(0, 0), max_q);
    float3 top_c = lerp(points[AVG_BASE + q00.y * PX + q00.x].rgb, points[AVG_BASE + q10.y * PX + q10.x].rgb, f.x);
    float3 bot_c = lerp(points[AVG_BASE + q01.y * PX + q01.x].rgb, points[AVG_BASE + q11.y * PX + q11.x].rgb, f.x);
    float3 all = lerp(lerp(top_c, bot_c, f.y), cells[CELLS].rgb, 0.20) * level;
    if (bad_num) {
        mirror[at.xy] = float4(all, c.a);
        return;
    }
    float bad = probe_garbage_weight(rgb, hi);
    bool changed = false;
    if (bad > 0.0) {
        rgb = lerp(rgb, all, bad);
        changed = true;
    }
    float cap = max(dot(all, LUMA) * most, 1e-6);
    float has = dot(rgb, LUMA);
    if (has > cap && has > 1e-6) {
        rgb *= cap * rcp(has);
        changed = true;
    }
    if (changed) {
        mirror[at.xy] = float4(rgb, c.a);
    }
}
#endif
#endif

#ifdef SAMPLE_SKY
TextureCube<float3> sky_probe : register(t1);
SamplerState sky_samp : register(s0);
groupshared uint gs_sbins[32];
groupshared float gs_stop;
#ifdef V2
groupshared float3 gs_sall[2];
groupshared float4 gs_stop_h[2];
groupshared float4 gs_sbot_h[2];

float3 ema_sky_rgb(float4 prev, float3 now_rgb) {
    float3 m = sanitize_rgb(now_rgb);
    float ml = dot(m, LUMA);
    if (ml > 8.0) {
        m *= 8.0 * rcp(ml);
        ml = 8.0;
    }
    bool has_prev = prev.a > 0.0 && !any(isnan(prev.rgb)) && !any(isinf(prev.rgb));
    if (!has_prev) return m;
    float3 prgb = sanitize_rgb(prev.rgb);
    float pl = dot(prgb, LUMA);
    bool big_jump = (ml > pl * 3.0 + 0.05) || (pl > ml * 3.0 + 0.05);
    return sanitize_rgb(lerp(prgb, m, big_jump ? 0.85 : 0.30));
}

// Samples the title's 6-face pre-exposed sky probe cubemap (256 Fibonacci
// directions, RAGE 9 world Z-up), trims sun-disk outliers above 8x median, and
// writes full-sphere mean (`SKY_IDX`) plus Lambertian-weighted upper/lower
// hemisphere means (`SKY_TOP_IDX`, `SKY_BOT_IDX`) using Wave32 reductions.
[RootSignature(RS_SKY)]
WAVE_ATTR
[numthreads(64, 1, 1)]
void sample_sky(uint3 gtid : SV_GroupThreadID) {
    uint tid = gtid.x;
    if (tid < 32u) {
        gs_sbins[tid] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    float4 samples[4];
    [unroll]
    for (uint k = 0u; k < 4u; k++) {
        uint i = tid + k * 64u;
        float z = 1.0 - (float(i) + 0.5) * (2.0 / 256.0);
        float r = sqrt(saturate(1.0 - z * z));
        float a = float(i) * 2.399963;
        float3 dir = float3(r * cos(a), r * sin(a), z);
        float3 sc = sanitize_rgb(sky_probe.SampleLevel(sky_samp, dir, 0.0));
        samples[k] = float4(sc, z);
        float l = dot(sc, LUMA);
        uint bin = l < exp2(-16.0) ? 0u : uint(clamp(int(floor(log2(l))) + 17, 1, 31));
        InterlockedAdd(gs_sbins[bin], 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    if (tid == 0u) {
        uint acc = 0u;
        uint med_bin = 0u;
        for (uint b = 0u; b < 32u; b++) {
            acc += gs_sbins[b];
            if (acc >= 128u) {
                med_bin = b;
                break;
            }
        }
        float med = med_bin == 0u ? 0.0 : exp2(float(med_bin) - 16.5);
        gs_stop = 8.0 * max(med, 1e-4);
    }
    GroupMemoryBarrierWithGroupSync();
    float cap = gs_stop;
    float3 psum = 0.0;
    float3 ptop = 0.0, pbot = 0.0;
    float wtop = 0.0, wbot = 0.0;
    [unroll]
    for (uint k = 0u; k < 4u; k++) {
        float3 sc = samples[k].xyz;
        float sz = samples[k].w;
        float l = dot(sc, LUMA);
        float3 tc = l > cap ? sc * (cap * rcp(l)) : sc;
        psum += tc;
        if (sz > 0.15) {
            ptop += tc * sz;
            wtop += sz;
        } else if (sz < -0.15) {
            float wz = -sz;
            pbot += tc * wz;
            wbot += wz;
        }
    }
    float3 wa = WaveActiveSum(psum);
    float4 wt = WaveActiveSum(float4(ptop, wtop));
    float4 wb = WaveActiveSum(float4(pbot, wbot));
    uint widx = tid >> 5u;
    if (WaveIsFirstLane()) {
        gs_sall[widx] = wa;
        gs_stop_h[widx] = wt;
        gs_sbot_h[widx] = wb;
    }
    GroupMemoryBarrierWithGroupSync();
    if (tid == 0u) {
        float3 mean_rgb = (gs_sall[0] + gs_sall[1]) * (1.0 / 256.0);
        float4 tt = gs_stop_h[0] + gs_stop_h[1];
        float4 tb = gs_sbot_h[0] + gs_sbot_h[1];
        float3 raw_top = tt.w > 1e-4 ? (tt.rgb * rcp(tt.w)) : mean_rgb;
        float3 raw_bot = tb.w > 1e-4 ? (tb.rgb * rcp(tb.w)) : mean_rgb;
        // Continuous monotonicity guard: if +Z is not brighter than -Z (e.g. a
        // Y-up cube or inverted horizon), softly blend back toward `mean_rgb`.
        float tl = dot(raw_top, LUMA);
        float bl = dot(raw_bot, LUMA);
        float conf = saturate((tl - bl) * rcp(max(tl + bl, 1e-4)) * 3.0);
        float3 top_rgb = lerp(mean_rgb, raw_top, conf);
        float3 bot_rgb = lerp(mean_rgb, raw_bot, conf);
        cells[SKY_IDX] = float4(ema_sky_rgb(cells[SKY_IDX], mean_rgb), 1.0);
        cells[SKY_TOP_IDX] = float4(ema_sky_rgb(cells[SKY_TOP_IDX], top_rgb), 1.0);
        cells[SKY_BOT_IDX] = float4(ema_sky_rgb(cells[SKY_BOT_IDX], bot_rgb), 1.0);
    }
}
#else
groupshared float3 gs_ssum[64];

// Samples the title's 6-face pre-exposed sky probe cubemap (256 Fibonacci
// directions), trims extreme sun-disk outliers above 8x median, and writes a
// camera-angle-invariant sky ambient mean into `cells[SKY_IDX]`.
[RootSignature(RS_SKY)]
[numthreads(64, 1, 1)]
void sample_sky(uint3 gtid : SV_GroupThreadID) {
    uint tid = gtid.x;
    if (tid < 32u) {
        gs_sbins[tid] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    float3 samples[4];
    for (uint k = 0u; k < 4u; k++) {
        uint i = tid + k * 64u;
        float z = 1.0 - (float(i) + 0.5) * (2.0 / 256.0);
        float r = sqrt(saturate(1.0 - z * z));
        float a = float(i) * 2.399963;
        float3 sc = sky_probe.SampleLevel(sky_samp, float3(r * cos(a), z, r * sin(a)), 0.0);
        if (any(isnan(sc)) || any(isinf(sc))) sc = 0.0;
        sc = max(sc, 0.0);
        samples[k] = sc;
        float l = dot(sc, LUMA);
        uint bin = l < exp2(-16.0) ? 0u : uint(clamp(int(floor(log2(l))) + 17, 1, 31));
        InterlockedAdd(gs_sbins[bin], 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    if (tid == 0u) {
        uint acc = 0u;
        uint med_bin = 0u;
        for (uint b = 0u; b < 32u; b++) {
            acc += gs_sbins[b];
            if (acc >= 128u) {
                med_bin = b;
                break;
            }
        }
        float med = med_bin == 0u ? 0.0 : exp2(float(med_bin) - 16.5);
        gs_stop = 8.0 * max(med, 1e-4);
    }
    GroupMemoryBarrierWithGroupSync();
    float cap = gs_stop;
    float3 psum = 0.0;
    for (uint k = 0u; k < 4u; k++) {
        float3 sc = samples[k];
        float l = dot(sc, LUMA);
        psum += l > cap ? sc * (cap * rcp(l)) : sc;
    }
    gs_ssum[tid] = psum;
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 32u; s > 0u; s >>= 1u) {
        if (tid < s) gs_ssum[tid] += gs_ssum[tid + s];
        GroupMemoryBarrierWithGroupSync();
    }
    if (tid == 0u) {
        float3 mean_rgb = gs_ssum[0] * (1.0 / 256.0);
        float ml = dot(mean_rgb, LUMA);
        if (ml > 8.0) {
            mean_rgb *= 8.0 * rcp(ml);
            ml = 8.0;
        }
        float4 prev = cells[SKY_IDX];
        bool has_prev = prev.a > 0.0 && !any(isnan(prev.rgb)) && !any(isinf(prev.rgb));
        float3 next = mean_rgb;
        if (has_prev) {
            float3 prgb = max(prev.rgb, 0.0);
            float pl = dot(prgb, LUMA);
            bool big_jump = (ml > pl * 3.0 + 0.05) || (pl > ml * 3.0 + 0.05);
            next = lerp(prgb, mean_rgb, big_jump ? 0.85 : 0.30);
        }
        cells[SKY_IDX] = float4(next, 1.0);
    }
}
#endif
#endif

#if defined(RAISE) || defined(TALLY_EXT)
float3 unpack(uint v) {
    return float3(v & 511u, (v >> 9u) & 511u, (v >> 18u) & 511u) * exp2(float(v >> 27u) - 24.0);
}

#ifndef V2
float3 scrub3(float3 v) {
    return float3(
        (isnan(v.x) || isinf(v.x)) ? 0.0 : max(v.x, 0.0),
        (isnan(v.y) || isinf(v.y)) ? 0.0 : max(v.y, 0.0),
        (isnan(v.z) || isinf(v.z)) ? 0.0 : max(v.z, 0.0)
    );
}
#endif
#endif

#ifdef TALLY_EXT
RWTexture2D<uint> light : register(u0);
Texture2D<uint2> stencil : register(t1);
groupshared uint gs_bins[32];
#ifdef V2
groupshared uint gs_counts[2]; // [0] = exterior geometry pixels, [1] = all geometry pixels

[RootSignature(RS_ST)]
WAVE_ATTR
[numthreads(16, 16, 1)]
void tally_ext(uint3 tid : SV_GroupThreadID, uint gi : SV_GroupIndex) {
    if (gi < 32u) {
        gs_bins[gi] = 0u;
    }
    if (gi < 2u) {
        gs_counts[gi] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (width > 0u && height > 0u) {
        int2 max_p = int2(width - 1u, height - 1u);
        int2 p = clamp(int2((float2(tid.xy) + 0.5) * (1.0 / 16.0) * float2(width, height)), int2(0, 0), max_p);
        float d = depth.Load(int3(p, 0));
        if (d > 1e-6) {
            InterlockedAdd(gs_counts[1], 1u);
            if ((stencil.Load(int3(p, 0)).g & 8u) == 0u) {
                InterlockedAdd(gs_counts[0], 1u);
                float3 w = sanitize_rgb(unpack(light[p]));
                float hi = max(w.r, max(w.g, w.b));
                if (hi > 1e-5 && probe_garbage_weight_h(w, hi) <= 0.5h) {
                    float lum = max(dot(w, LUMA), 1e-5);
                    uint bin = uint(clamp(int(floor(log2(lum))) + 17, 0, 31));
                    InterlockedAdd(gs_bins[bin], 1u);
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0u) {
        uint total = 0u;
        [unroll]
        for (uint b = 0u; b < 32u; b++) {
            total += gs_bins[b];
        }
        float4 prev = cells[EXT_IDX];
        bool has_prev = prev.y > 0.0 && !any(isnan(prev)) && !any(isinf(prev)) && prev.x > 0.0;
        float ext_frac = gs_counts[1] > 0u ? saturate(float(gs_counts[0]) * rcp(float(gs_counts[1]))) : 0.0;
        float safe_dt = (isnan(dt) || isinf(dt)) ? 0.033 : clamp(dt, 0.0, 1.0);
        float max_delta = max(safe_dt * 1.5, 0.04);
        if (total >= 4u) {
            uint acc = 0u;
            uint med_bin = 16u;
            uint q75_bin = 16u;
            bool got_med = false;
            for (uint b = 0u; b < 32u; b++) {
                acc += gs_bins[b];
                if (!got_med && acc * 2u >= total) {
                    med_bin = b;
                    got_med = true;
                }
                if (acc * 4u >= total * 3u) {
                    q75_bin = b;
                    break;
                }
            }
            float med = clamp(exp2(float(med_bin) - 16.5), 1e-4, 8.0);
            float q75 = clamp(exp2(float(q75_bin) - 16.5), med, min(med * 6.0 + 0.08, 8.0));
            float next_p50 = med;
            float next_p75 = q75;
            float next_frac = ext_frac;
            if (has_prev) {
                float lp = log2(clamp(prev.x, 1e-4, 8.0));
                float lq = log2(clamp(max(prev.z, prev.x), 1e-4, 8.0));
                next_p50 = exp2(clamp(lerp(lp, log2(med), 0.25), lp - max_delta, lp + max_delta));
                next_p75 = exp2(clamp(lerp(lq, log2(q75), 0.25), lq - max_delta, lq + max_delta));
                next_frac = lerp(saturate(prev.w), ext_frac, 0.20);
            }
            cells[EXT_IDX] = float4(next_p50, 1.0, next_p75, next_frac);
        } else if (has_prev) {
            // Preserve last outdoor reference while smoothly decaying exterior coverage indoors.
            cells[EXT_IDX] = float4(clamp(prev.x, 1e-4, 8.0), 1.0, clamp(max(prev.z, prev.x), 1e-4, 8.0), prev.w * 0.85);
        }
    }
}
#else

// Tracks the smoothed median log-luminance of exterior pixels (scene stencil
// bit 3 `0x08` clear) directly from the title's diffuse probe resolve output.
// Prevents outdoor shaded ground/walls from being crushed to the dark-room
// floor when all sunlit surfaces leave the frame (which caused auto-exposure
// to surge and left characters/dynamic props glowing against black terrain).
[RootSignature(RS_ST)]
[numthreads(16, 16, 1)]
void tally_ext(uint3 tid : SV_GroupThreadID, uint gi : SV_GroupIndex) {
    if (gi < 32u) {
        gs_bins[gi] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (width > 0u && height > 0u) {
        int2 max_p = int2(width - 1u, height - 1u);
        int2 p = clamp(int2((float2(tid.xy) + 0.5) * (1.0 / 16.0) * float2(width, height)), int2(0, 0), max_p);
        float d = depth.Load(int3(p, 0));
        if (d > 1e-6 && (stencil.Load(int3(p, 0)).g & 8u) == 0u) {
            float3 w = scrub3(unpack(light[p]));
            float hi = max(w.r, max(w.g, w.b));
            if (hi > 1e-5 && probe_garbage_weight(w, hi) <= 0.5) {
                float lum = max(dot(w, LUMA), 1e-5);
                uint bin = uint(clamp(int(floor(log2(lum))) + 17, 0, 31));
                InterlockedAdd(gs_bins[bin], 1u);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0u) {
        uint total = 0u;
        [unroll]
        for (uint b = 0u; b < 32u; b++) {
            total += gs_bins[b];
        }
        if (total >= 4u) {
            uint acc = 0u;
            uint med_bin = 16u;
            for (uint b = 0u; b < 32u; b++) {
                acc += gs_bins[b];
                if (acc * 2u >= total) {
                    med_bin = b;
                    break;
                }
            }
            float med = exp2(float(med_bin) - 16.5);
            float4 prev = cells[EXT_IDX];
            bool has_prev = prev.y > 0.0 && !isnan(prev.x) && !isinf(prev.x) && prev.x > 0.0;
            float next = has_prev ? exp2(lerp(log2(prev.x), log2(med), 0.35)) : med;
            cells[EXT_IDX] = float4(next, 1.0, 0.0, 0.0);
        }
    }
}
#endif
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
#ifdef USE_STENCIL
Texture2D<uint2> stencil : register(t1);
#endif

#ifndef V2
#if AO_N == 4
static const float2 BAYER_CS[4] = {
    float2(1.0, 0.0),
    float2(0.92387953, 0.38268343),
    float2(0.70710678, 0.70710678),
    float2(0.38268343, 0.92387953),
};
static const float2 AO_BASE[4] = {
    float2(0.35355339, 0.0),
    float2(0.0, 0.61237244),
    float2(-0.79056942, 0.0),
    float2(0.0, -0.93541435),
};
#else
static const float2 BAYER_CS[4] = {
    float2(1.0, 0.0),
    float2(0.98078528, 0.19509032),
    float2(0.92387953, 0.38268343),
    float2(0.83146961, 0.55557023),
};
static const float2 AO_BASE[8] = {
    float2(0.25, 0.0),
    float2(0.30618622, 0.30618622),
    float2(0.0, 0.55901699),
    float2(-0.46770717, 0.46770717),
    float2(-0.75, 0.0),
    float2(-0.58630197, -0.58630197),
    float2(0.0, -0.90138782),
    float2(0.68465320, -0.68465320),
};
#endif
#endif

uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) {
        e = min(e + 1, 31);
        scale = exp2(float(24 - e));
    }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9u) | (m.b << 18u) | (uint(e) << 27u);
}

#ifdef V2
// 32x33 padded FP32 linear-depth tile (16x16 group + 8-px halo, 4,224 B):
// serves center, 4 normal neighbors, and all near-radius (2-5 px) AO taps with 0 extra texture loads.
groupshared float gs_z[32][33];
#ifdef USE_STENCIL
// 18x19 padded interior-stencil tile (16x16 group + 1-px halo, 1,368 B).
groupshared uint gs_st[18][19];
#endif

#if AO_N == 4
#define AO_SLICES 2
#define AO_SLICE_STEP 1.57079633
#else
#define AO_SLICES 3
#define AO_SLICE_STEP 1.04719755
#endif

#ifdef USE_STENCIL
[RootSignature(RS_ST)]
#else
[RootSignature(RS)]
#endif
WAVE_ATTR
[numthreads(16, 16, 1)]
void raise(uint3 at : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID, uint3 gid_grp : SV_GroupID, uint gi : SV_GroupIndex) {
    if (width == 0u || height == 0u) return;
    int2 max_p = int2(width - 1u, height - 1u);
    int2 z_origin = int2(gid_grp.xy) * 16 - int2(8, 8);
    // 2D-tiled 4 loads/thread (contiguous 16x2 reads per Wave32 for L1TEX locality).
    [unroll]
    for (uint k = 0u; k < 4u; k++) {
        uint lx = gtid.x + (k & 1u) * 16u;
        uint ly = gtid.y + (k >> 1u) * 16u;
        int2 sp = clamp(z_origin + int2(lx, ly), int2(0, 0), max_p);
        float d = depth.Load(int3(sp, 0));
        gs_z[ly][lx] = min(near * rcp(max(d, 1e-7)), 1000.0);
    }
#ifdef USE_STENCIL
    int2 st_origin = int2(gid_grp.xy) * 16 - int2(1, 1);
    [unroll]
    for (uint s = 0u; s < 2u; s++) {
        uint lin = gi + s * 256u;
        if (lin < 324u) {
            uint sy = lin / 18u;
            uint sx = lin - sy * 18u;
            int2 sp = clamp(st_origin + int2(sx, sy), int2(0, 0), max_p);
            gs_st[sy][sx] = ((stencil.Load(int3(sp, 0)).g & 8u) != 0u) ? 1u : 0u;
        }
    }
#endif
    GroupMemoryBarrierWithGroupSync();
    if (at.x >= width || at.y >= height) return;

    int2 p = int2(at.xy);
    int cx_l = int(gtid.x) + 8;
    int cy_l = int(gtid.y) + 8;
    float2 size = float2(width, height);
    float2 inv_size = rcp(size);
    // View space (`seen_fast`): +X right, +Y screen-up (`proj.y = -tan_y`), +Z forward.
    // (RAGE 9 world space is Z-up, so `n.y` tracks world `N.z` at normal camera pitch.)
    float2 proj = float2(tan_y * size.x * inv_size.y, -tan_y);
    float2 c_ray = ((float2(p) + 0.5) * inv_size * 2.0 - 1.0) * proj;
    float2 dray = 2.0 * inv_size * proj;

    float cz = gs_z[cy_l][cx_l];
    float3 c = float3(c_ray * cz, cz);
    float inv_cz = rcp(max(cz, 0.05));
    bool wave_all_sky = WaveActiveAllTrue(cz >= 180.0);

    float zl = gs_z[cy_l][cx_l - 1];
    float zr = gs_z[cy_l][cx_l + 1];
    float zu = gs_z[cy_l - 1][cx_l];
    float zd = gs_z[cy_l + 1][cx_l];

    float int_w = 1.0;
#ifdef USE_STENCIL
    {
        uint sx_c = gtid.x + 1u;
        uint sy_c = gtid.y + 1u;
        float is_int_c = float(gs_st[sy_c][sx_c]);
        if (!wave_all_sky && cz < 180.0) {
            float inv_cz_s = rcp(max(cz, 0.1));
            float sw = 2.0;
            float ss = 2.0 * is_int_c;
            if (abs(zl - cz) * inv_cz_s < 0.08) { ss += float(gs_st[sy_c][sx_c - 1u]); sw += 1.0; }
            if (abs(zr - cz) * inv_cz_s < 0.08) { ss += float(gs_st[sy_c][sx_c + 1u]); sw += 1.0; }
            if (abs(zu - cz) * inv_cz_s < 0.08) { ss += float(gs_st[sy_c - 1u][sx_c]); sw += 1.0; }
            if (abs(zd - cz) * inv_cz_s < 0.08) { ss += float(gs_st[sy_c + 1u][sx_c]); sw += 1.0; }
            int_w = ss * rcp(sw);
        } else {
            int_w = is_int_c;
        }
    }
#endif
    float ext_w = 1.0 - int_w;

    float16_t3 n_h = float16_t3(0.0h, 0.0h, -1.0h);
    float open = 1.0;
    if (!wave_all_sky && cz < 180.0) {
        float3 l = float3((c_ray + float2(-dray.x, 0.0)) * zl, zl);
        float3 r = float3((c_ray + float2( dray.x, 0.0)) * zr, zr);
        float3 u = float3((c_ray + float2(0.0, -dray.y)) * zu, zu);
        float3 d = float3((c_ray + float2(0.0,  dray.y)) * zd, zd);
        float3 dx = abs(zl - cz) < abs(zr - cz) ? (c - l) : (r - c);
        float3 dy = abs(zu - cz) < abs(zd - cz) ? (c - u) : (d - c);
        float3 cr = cross(dy, dx);
        float cr_len2 = dot(cr, cr);
        float3 n_f = cr_len2 > 1e-12 ? cr * rsqrt(cr_len2) : float3(0.0, 0.0, -1.0);
        if (dot(n_f, c) > 0.0) n_f = -n_f;
        n_h = float16_t3(n_f);

        float s_norm = clamp(max(strength, 0.0) * 1.5, 0.0, 2.0) * max(ao_scale, 0.0);
        float px_world = max(radius, 0.05) * size.y * rcp(max(2.0 * tan_y * cz, 1e-4));
        float ao_fade = (1.0 - smoothstep(45.0, 110.0, cz)) * smoothstep(1.4, 3.6, px_world);
        if (s_norm > 0.0 && ao_fade > 0.0) {
            // Interleaved Gradient Noise (Jimenez 2014) with bounded 64-frame temporal phase.
            float2 jp = float2(p) + float2(5.588238, 5.588238) * float(frame_idx & 63u);
            float ign = frac(52.9829189 * frac(0.06711056 * jp.x + 0.00583715 * jp.y));
            float jitter_r = frac(ign * 1.61803398 + 0.37);

            // Dual-radius: near tight contact (2-5 px, strictly inside +-8 px LDS halo)
            // + medium crevice (10-22 px at close/mid range, shrinking with distance).
            float r_near_base = clamp(px_world * 0.14, 2.0, 5.5);
            float r_near = r_near_base * lerp(0.68, 1.05, jitter_r);
            float r_med_base = clamp(px_world * 0.42, max(r_near_base * 1.8, 6.0), 22.0);
            float r_med = r_med_base * lerp(0.70, 1.10, 1.0 - jitter_r);

            float meter_per_px = 2.0 * tan_y * cz * inv_size.y;
            float rn_world = max(r_near_base * meter_per_px * 1.45, 0.12);
            float rm_world = max(max(radius, 0.25) * 1.35, r_med_base * meter_per_px * 1.15);
            float inv_r2_n = rcp(rn_world * rn_world);
            float inv_r2_m = rcp(rm_world * rm_world);
            float inv_jump_n = rcp(max(0.028 * cz, 0.065));
            float inv_jump_m = rcp(max(0.065 * cz, 0.16));
            float bias_n = 0.0025 * cz + 0.008;
            float bias_m = 0.008 * cz + 0.022;

            float base_ang = ign * AO_SLICE_STEP;
            float2 dir;
            sincos(base_ang, dir.y, dir.x);
            float16_t sum_near = 0.0h;
            float16_t sum_med = 0.0h;
            [unroll]
            for (int sl = 0; sl < AO_SLICES; sl++) {
                [unroll]
                for (int side = -1; side <= 1; side += 2) {
                    float2 sdir = dir * float(side);
                    // Near contact tap (always inside +-8 px LDS halo, 0 global loads).
                    int2 io_n = clamp(int2(round(sdir * r_near)), int2(-8, -8), int2(8, 8));
                    float sz_n = gs_z[cy_l + io_n.y][cx_l + io_n.x];
                    if (sz_n < 180.0) {
                        float3 vn = float3((c_ray + float2(io_n) * dray) * sz_n, sz_n) - c;
                        float vvn = dot(vn, vn);
                        float over_n = dot(vn, n_f) - bias_n;
                        float rw_n = saturate(1.0 - vvn * inv_r2_n);
                        float tn = saturate(1.0 - abs(vn.z) * inv_jump_n);
                        rw_n *= tn * tn * (3.0 - 2.0 * tn);
                        sum_near += float16_t(max(over_n, 0.0) * rsqrt(vvn + 1e-6) * rw_n);
                    }
                    // Medium crevice tap (10-22 px; direct L1TEX load avoids divergent LDS branch).
                    int2 io_m = int2(round(sdir * r_med));
                    float dm = depth.Load(int3(clamp(p + io_m, int2(0, 0), max_p), 0));
                    float sz_m = min(near * rcp(max(dm, 1e-7)), 1000.0);
                    if (sz_m < 180.0) {
                        float3 vm = float3((c_ray + float2(io_m) * dray) * sz_m, sz_m) - c;
                        float vvm = dot(vm, vm);
                        float over_m = dot(vm, n_f) - bias_m;
                        float rw_m = saturate(1.0 - vvm * inv_r2_m);
                        float tm = saturate(1.0 - abs(vm.z) * inv_jump_m);
                        rw_m *= tm * tm * (3.0 - 2.0 * tm);
                        sum_med += float16_t(max(over_m, 0.0) * rsqrt(vvm + 1e-6) * rw_m);
                    }
                }
#if AO_SLICES == 2
                dir = float2(-dir.y, dir.x);
#else
                dir = float2(dir.x * 0.5 - dir.y * 0.8660254, dir.x * 0.8660254 + dir.y * 0.5);
#endif
            }
            static const float INV_TAPS = 1.0 / float(AO_SLICES * 2);
            float avg_near = float(sum_near) * INV_TAPS;
            float avg_med = float(sum_med) * INV_TAPS;
            // Attenuate wide medium ring on very close faces (< 1.8 m) to keep skin clean.
            float med_near_fade = smoothstep(0.6, 1.8, cz);
            float ao_near = saturate(1.0 - s_norm * 2.1 * avg_near);
            float ao_med = saturate(1.0 - s_norm * 1.6 * avg_med * med_near_fade);
            float ao_comb = ao_near * ao_med;
            float min_open = lerp(0.42, 0.28, int_w);
            open = lerp(1.0, lerp(min_open, 1.0, ao_comb), ao_fade);
        }
    }

    uint raw_was = light[p];
    float3 was = sanitize_rgb(unpack(raw_was));
    float was_hi = max(was.r, max(was.g, was.b));
    float3 room_col = sanitize_rgb(cells[CELLS].rgb);
    float room_l = max(dot(room_col, LUMA), 1e-4);

    float ext_p50 = 0.0;
    float ext_p75 = 0.0;
    float3 sky_mean_rgb = 0.0;
    float sky_l = 0.0;
    bool has_sky = false;
    float4 sky_top_raw = 0.0;
    float4 sky_bot_raw = 0.0;
#ifdef USE_STENCIL
    {
        float4 ext_raw = cells[EXT_IDX];
        if (ext_raw.y > 0.0 && !isnan(ext_raw.x) && !isinf(ext_raw.x)) {
            ext_p50 = clamp(ext_raw.x, 0.0, 8.0);
            float q75 = (isnan(ext_raw.z) || isinf(ext_raw.z)) ? ext_p50 : ext_raw.z;
            ext_p75 = clamp(max(q75, ext_p50), 0.0, 8.0);
        }
        float4 sky_raw = cells[SKY_IDX];
        if (sky_raw.a > 0.0 && !any(isnan(sky_raw.rgb)) && !any(isinf(sky_raw.rgb))) {
            sky_mean_rgb = sanitize_rgb(sky_raw.rgb);
            sky_l = dot(sky_mean_rgb, LUMA);
            if (sky_l > 1e-5) {
                if (sky_l > 8.0) {
                    sky_mean_rgb *= 8.0 * rcp(sky_l);
                    sky_l = 8.0;
                }
                has_sky = true;
                sky_top_raw = cells[SKY_TOP_IDX];
                sky_bot_raw = cells[SKY_BOT_IDX];
            }
        }
    }
#endif
    // Smooth outdoor daylight factor: 0 at night (preserves moody darks), 1 in bright daylight.
    float ext_energy = max(sky_l, max(ext_p75, room_l * 1.35));
    float outdoor_day = smoothstep(0.025, 0.16, ext_energy);

    // 3-color hemisphere GI (sky zenith + warm ground bounce + horizontal-wall wrap bounce).
    float16_t3 ext_hemi_tint = float16_t3(1.0h, 1.0h, 1.0h);
    float16_t3 hemi_mod = float16_t3(1.0h, 1.0h, 1.0h);
    float16_t up_dot = n_h.y;
    float16_t w_sky = saturate(up_dot);
    float16_t w_gnd = saturate(-up_dot);
    float16_t w_horz = 1.0h - abs(up_dot);
    if (hemi_scale > 0.0 || bounce_scale > 0.0) {
        float4 ht_raw = cells[HEMI_TOP_IDX];
        float4 hb_raw = cells[HEMI_BOT_IDX];
        float16_t3 scr_top = ht_raw.a > 0.0 ? norm_tint_h(ht_raw.rgb, float16_t3(1.0h, 1.0h, 1.0h)) : float16_t3(1.0h, 1.0h, 1.0h);
        float16_t3 scr_bot = hb_raw.a > 0.0 ? norm_tint_h(hb_raw.rgb, float16_t3(1.0h, 1.0h, 1.0h)) : float16_t3(1.0h, 1.0h, 1.0h);

        // Unit-luma Rayleigh daylight sky & warm ground bounce baselines.
        float16_t3 rayleigh_sky = lerp(float16_t3(0.92h, 0.98h, 1.12h), float16_t3(0.84h, 1.01h, 1.34h), float16_t(outdoor_day));
        float16_t3 warm_gnd = lerp(float16_t3(1.02h, 1.00h, 0.96h), float16_t3(1.12h, 0.99h, 0.82h), float16_t(outdoor_day));
        float16_t3 ext_top = has_sky && sky_top_raw.a > 0.0
            ? lerp(norm_tint_h(sky_top_raw.rgb, rayleigh_sky), float16_t3(1.0h, 1.0h, 1.0h), 0.25h)
            : lerp(rayleigh_sky, scr_top, 0.35h);
        float16_t3 ext_bot = has_sky && sky_bot_raw.a > 0.0
            ? lerp(norm_tint_h(sky_bot_raw.rgb, warm_gnd), warm_gnd, 0.35h)
            : lerp(warm_gnd, scr_bot, 0.45h);
        ext_top = clamp(ext_top, float16_t3(0.65h, 0.75h, 0.80h), float16_t3(1.30h, 1.25h, 1.45h));
        ext_bot = clamp(ext_bot, float16_t3(0.75h, 0.75h, 0.65h), float16_t3(1.30h, 1.20h, 1.15h));

        float16_t3 int_top = lerp(float16_t3(0.94h, 0.99h, 1.08h), scr_top, 0.50h);
        float16_t3 int_bot = lerp(float16_t3(1.10h, 0.99h, 0.86h), scr_bot, 0.50h);

        float16_t2 bdir = float16_t2(0.0h, 0.0h);
        float16_t bstr = 0.0h;
        float4 bd_raw = cells[BOUNCE_DIR_IDX];
        if (bd_raw.w > 0.0 && !any(isnan(bd_raw.xyz)) && !any(isinf(bd_raw.xyz))) {
            bdir = float16_t2(clamp(bd_raw.xy, -1.0, 1.0));
            bstr = float16_t(saturate(bd_raw.z));
        }
        float16_t wrap = saturate(0.5h + 0.5h * dot(n_h.xy, bdir));
        float16_t bw = saturate(bstr * float16_t(min(bounce_scale, 2.0)) * 0.55h);
        float16_t3 ext_horz = lerp(ext_top * 0.96h, ext_bot * 1.10h, wrap * bw + 0.5h * (1.0h - bw));
        float16_t3 int_horz = lerp(int_top * 0.96h, int_bot * 1.08h, wrap * bw + 0.5h * (1.0h - bw));

        float16_t3 ext_raw_h = w_sky * (ext_top * 1.14h) + w_horz * ext_horz + w_gnd * (ext_bot * 0.80h);
        float16_t3 int_raw_h = w_sky * (int_top * 1.10h) + w_horz * int_horz + w_gnd * (int_bot * 0.82h);
        float16_t3 raw_h = lerp(ext_raw_h, int_raw_h, float16_t(int_w));

        float16_t hs = float16_t(min(max(hemi_scale, 0.0), 2.5) * 0.85);
        hemi_mod = clamp(1.0h + (raw_h - 1.0h) * hs, float16_t3(0.58h, 0.58h, 0.58h), float16_t3(1.42h, 1.42h, 1.42h));
        // Cap hemisphere mean energy <= 1.22 to preserve anti-self-glow feedback bound.
        float16_t hl = dot(hemi_mod, LUMA_H);
        if (hl > 1.22h) {
            hemi_mod *= 1.22h * rcp(hl);
        }
        float16_t3 ext_t = lerp(float16_t3(1.0h, 1.0h, 1.0h), ext_raw_h, float16_t(saturate(hemi_scale)));
        float16_t etl = max(dot(ext_t, LUMA_H), float16_t(1e-4));
        ext_hemi_tint = ext_t * rcp(etl);
    }

    float3 found;
    float bound = most;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
    } else {
        float2 g = (float2(p) + 0.5) * inv_size * float2(PX, PY) - 0.5;
        int2 g0 = int2(floor(g));
        float2 f = g - float2(g0);
        int2 max_q = int2(PX - 1, PY - 1);
        float4 sr = 0.0, sg = 0.0, sb = 0.0;
        float wsum = 0.0;
        [unroll]
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), max_q);
            uint pidx = uint(q.y * PX + q.x);
            float z = points[AVG_BASE + pidx].w;
            float2 b = float2((k & 1) ? f.x : 1.0 - f.x, (k >> 1) ? f.y : 1.0 - f.y);
            float w = (b.x * b.y + 1e-3) * rcp(0.02 + abs(z - cz) * inv_cz);
            uint at0 = pidx * 3u;
            sr += w * points[at0];
            sg += w * points[at0 + 1u];
            sb += w * points[at0 + 2u];
            wsum += w;
        }
        float inv_w = rcp(max(wsum, 1e-6));
        float3 all = float3(sr.w, sg.w, sb.w) * inv_w;
        float3 nf3 = float3(n_h);
        float dir_scale = clamp(0.85 * max(bounce_scale, 0.0), 0.0, 1.15);
        float dir_w = dir_scale * (1.0 - smoothstep(140.0, 180.0, cz));
        found = all + (dir_w * inv_w) * float3(dot(sr.xyz, nf3), dot(sg.xyz, nf3), dot(sb.xyz, nf3));
        found = clamp(found, 0.35 * all, 1.65 * all);
        // Reduced interior wash-out (0.28 vs stock 0.45) restores room light/dark contrast.
        float room_mix = lerp(0.32, 0.28, int_w);
        found = lerp(found, room_col, room_mix) * float3(hemi_mod) * (level * open);
        found = sanitize_rgb(found);
        float room_floor_k = lerp(0.42, 0.26, int_w) * level;
        found = max(found, room_col * float3(hemi_mod) * (room_floor_k * open));
        found = max(found, float3(0.020, 0.022, 0.026) * open);
        bound = fresh > 0.0 ? lerp(1.0, most, saturate(cells[CELLS].a / fresh)) : most;
    }

    float3 ext_sky_floor = 0.0;
#ifdef USE_STENCIL
    {
        float sky_scale = air;
        if (constant == 0.0 && sky_scale > 0.0 && ext_w > 0.0) {
            if (has_sky) {
                // Avoid double-saturating `sky_mean_rgb` when `ext_hemi_tint` already
                // carries the cubemap's upper/lower hemisphere chromaticity.
                float16_t3 mean_t = norm_tint_h(sky_mean_rgb, float16_t3(1.0h, 1.0h, 1.0h));
                float3 srgb = float3(lerp(mean_t, ext_hemi_tint, float16_t(saturate(hemi_scale)))) * sky_l;
                srgb = lerp(float3(sky_l, sky_l, sky_l), srgb, 0.80);
                ext_sky_floor = srgb * (sky_scale * open);
            } else if (shade_lift > 0.0 && outdoor_day > 0.0) {
                // Fallback when title sky probe is unbound: anchor exterior open-shade
                // floor to the exterior p75 diffuse quartile (capped <= 0.45) + room mean
                // so deep outdoor overhangs keep readable sky-lit bounce.
                float fb_luma = clamp(max(ext_p75 * 0.28, room_l * 0.48), 0.0, 0.45) * outdoor_day;
                float sky_gain = min(sky_scale * (1.0 / 0.35), 2.5) * saturate(shade_lift);
                ext_sky_floor = float3(ext_hemi_tint) * (fb_luma * sky_gain * open);
            }
        }
    }
#endif
    float3 ext_floor = max(found, ext_sky_floor);
    float3 floor_c = lerp(ext_floor, found, int_w);
    float found_l = max(dot(found, LUMA), 1e-6);
    float ext_floor_l = dot(ext_floor, LUMA);
    float ext_ref = max(max(found_l, max(ext_p50, ext_p75)), ext_floor_l);
    float safe_base = lerp(ext_ref, found_l, int_w);

    float bad = float(probe_garbage_weight_h(was, was_hi));
    if (bad > 0.0) {
        float was_l = dot(was, LUMA);
        float safe_l = min(was_l, safe_base * 1.25);
        was = lerp(was, float3(safe_l, safe_l, safe_l), bad);
    }

    // Apply dual-radius contact AO gently to surviving title indirect diffuse `was`
    // (protects bright sunlit indirect & skin while grounding crevices outdoors/indoors).
    if (constant == 0.0 && open < 0.999) {
        float was_l_pre = dot(was, LUMA);
        float bright_prot = 1.0 - 0.55 * smoothstep(ext_ref * 0.85, ext_ref * 2.5 + 0.05, was_l_pre);
        float ao_on_was = lerp(0.55 * bright_prot, 0.85, int_w);
        was *= lerp(1.0, open, ao_on_was);
    }

    float int_top = max(found_l * bound, 1e-6);
    float ext_mult = most > 0.0 ? max(bound, 4.0) : 0.0;
    float ext_top = max(ext_ref * ext_mult, 1e-6);
    float top = lerp(ext_top, int_top, int_w);
    float has = dot(was, LUMA);
    if (has > top && has > 1e-6) {
        float ratio = has * rcp(top);
        was *= top * rcp(has);
        float excess = smoothstep(1.0, 2.0, ratio);
        float blue_leak = smoothstep(1.15, 1.8, was.b * rcp(max(was.r, 1e-6)));
        float3 warm = found * (top * rcp(found_l));
        was = lerp(was, warm, 0.70 * int_w * excess * blue_leak);
    }

    // C1 smooth floor merge preserves subtle gradient detail inside deep shade.
    float floor_l = dot(floor_c, LUMA);
    float3 out_c = soft_max3(was, floor_c, 0.015 + 0.15 * floor_l);

    // Adaptive exterior shadow-lift toe (luma < 0.04 linear, fading out by ~0.12):
    // scaled by ext_w (0 indoors), outdoor_day (0 at night), sky visibility, and AO.
    if (constant == 0.0 && shade_lift > 0.0 && ext_w > 0.0 && outdoor_day > 0.0) {
        float sky_vis = lerp(0.50, 1.0, saturate(0.5 + 0.5 * float(up_dot))) * lerp(0.55, 1.0, open);
        float cur_l = dot(out_c, LUMA);
        float toe_fade = 1.0 - smoothstep(0.0, 0.04 * max(shade_lift, 0.25) + 0.08, cur_l);
        float toe_add = min(0.038 * shade_lift, 0.12) * outdoor_day * ext_w * sky_vis * (toe_fade * toe_fade);
        out_c += float3(ext_hemi_tint) * toe_add;
    }

    uint packed = pack(sanitize_rgb(out_c));
    if (packed != raw_was) {
        light[p] = packed;
    }
}
#else
#ifdef USE_STENCIL
[RootSignature(RS_ST)]
#else
[RootSignature(RS)]
#endif
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float2 size = float2(width, height);
    int2 max_p = int2(width - 1u, height - 1u);
    float2 inv_size = rcp(size);
    float2 proj = float2(tan_y * size.x * inv_size.y, -tan_y);
    float3 c = seen_fast(p, max_p, inv_size, proj);
    float3 n = float3(0.0, 0.0, -1.0);
    float open = 1.0;
    float4 nb_z = 1000.0;
    if (c.z < 180.0) {
        float3 l = seen_fast(p + int2(-1, 0), max_p, inv_size, proj);
        float3 r = seen_fast(p + int2(1, 0), max_p, inv_size, proj);
        float3 u = seen_fast(p + int2(0, -1), max_p, inv_size, proj);
        float3 d = seen_fast(p + int2(0, 1), max_p, inv_size, proj);
        nb_z = float4(l.z, r.z, u.z, d.z);
        float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
        float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
        n = normalize(cross(dy, dx) + float3(0.0, 0.0, -1e-9));
        if (dot(n, c) > 0.0) n = -n;
        float px = min(radius * size.y * rcp(2.0 * tan_y * c.z), 48.0);
        float ao_fade = smoothstep(1.2, 2.0, px);
        if (strength > 0.0 && ao_fade > 0.0) {
            uint bayer_idx = ((uint(p.x) & 1u) * 2u + (uint(p.y) & 1u) * 3u) & 3u;
            float2 rot = BAYER_CS[bayer_idx];
            float inv_r2 = rcp(radius * radius);
            float inv_jump = rcp(max(0.055 * c.z, 0.14));
            float bias = 0.012 * c.z + 0.025;
            float sum = 0.0;
            [unroll]
            for (int i = 0; i < AO_N; i++) {
                float2 base_o = AO_BASE[i];
                float2 o = float2(base_o.x * rot.x - base_o.y * rot.y, base_o.x * rot.y + base_o.y * rot.x) * px;
                float3 sp = seen_fast(p + int2(round(o)), max_p, inv_size, proj);
                if (sp.z >= 180.0) continue;
                float3 v = sp - c;
                float vv = dot(v, v);
                float over = dot(v, n) - bias;
                float range_w = saturate(1.0 - vv * inv_r2);
                float t = saturate(1.0 - abs(v.z) * inv_jump);
                range_w *= t * t * (3.0 - 2.0 * t);
                sum += max(over, 0.0) * rsqrt(vv + 1e-6) * range_w;
            }
            float ao = saturate(1.0 - strength * (1.15 / float(AO_N)) * sum);
            open = lerp(1.0, lerp(0.65, 1.0, ao), ao_fade);
        }
    }
    uint raw_was = light[p];
    float3 was = scrub3(unpack(raw_was));
    float was_hi = max(was.r, max(was.g, was.b));
    float3 room_col = cells[CELLS].rgb;
    float3 found;
    float bound = most;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
    } else {
        float2 g = (float2(p) + 0.5) * inv_size * float2(PX, PY) - 0.5;
        int2 g0 = int2(floor(g));
        float2 f = g - float2(g0);
        int2 max_q = int2(PX - 1, PY - 1);
        float inv_cz = rcp(c.z);
        float4 sr = 0.0, sg = 0.0, sb = 0.0;
        float wsum = 0.0;
        [unroll]
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), max_q);
            uint pidx = uint(q.y * PX + q.x);
            float z = points[AVG_BASE + pidx].w;
            float2 b = float2((k & 1) ? f.x : 1.0 - f.x, (k >> 1) ? f.y : 1.0 - f.y);
            float w = (b.x * b.y + 1e-3) * rcp(0.02 + abs(z - c.z) * inv_cz);
            uint at0 = pidx * 3u;
            sr += w * points[at0];
            sg += w * points[at0 + 1u];
            sb += w * points[at0 + 2u];
            wsum += w;
        }
        float inv_w = rcp(wsum);
        float3 all = float3(sr.w, sg.w, sb.w) * inv_w;
        float dir_w = 0.65 * (1.0 - smoothstep(140.0, 180.0, c.z));
        found = all + (dir_w * inv_w) * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n));
        found = clamp(found, 0.50 * all, 1.50 * all);
        found = lerp(found, room_col, 0.45) * level * open;
        found = scrub3(found);
        // Scene-adaptive shadow fill: lifts crushed daytime tree/shack shadows when
        // `OCCLUDED_WALKS` blocks sun bounce, while staying dark at night.
        found = max(found, room_col * (0.40 * level) * open);
        found = max(found, float3(0.025, 0.028, 0.032) * open);
        bound = fresh > 0.0 ? lerp(1.0, most, saturate(cells[CELLS].a / fresh)) : most;
    }
    float int_w = 1.0;
    float ext_med = 0.0;
    float3 ext_sky_floor = 0.0;
#ifdef USE_STENCIL
    {
        float is_int_c = ((stencil.Load(int3(p, 0)).g & 8u) != 0u) ? 1.0 : 0.0;
        if (c.z < 180.0) {
            float inv_cz_s = rcp(max(c.z, 0.1));
            float sw = 2.0;
            float ss = 2.0 * is_int_c;
            if (abs(nb_z.x - c.z) * inv_cz_s < 0.08) {
                int2 sp = clamp(p + int2(-1, 0), int2(0, 0), max_p);
                ss += ((stencil.Load(int3(sp, 0)).g & 8u) != 0u) ? 1.0 : 0.0;
                sw += 1.0;
            }
            if (abs(nb_z.y - c.z) * inv_cz_s < 0.08) {
                int2 sp = clamp(p + int2(1, 0), int2(0, 0), max_p);
                ss += ((stencil.Load(int3(sp, 0)).g & 8u) != 0u) ? 1.0 : 0.0;
                sw += 1.0;
            }
            if (abs(nb_z.z - c.z) * inv_cz_s < 0.08) {
                int2 sp = clamp(p + int2(0, -1), int2(0, 0), max_p);
                ss += ((stencil.Load(int3(sp, 0)).g & 8u) != 0u) ? 1.0 : 0.0;
                sw += 1.0;
            }
            if (abs(nb_z.w - c.z) * inv_cz_s < 0.08) {
                int2 sp = clamp(p + int2(0, 1), int2(0, 0), max_p);
                ss += ((stencil.Load(int3(sp, 0)).g & 8u) != 0u) ? 1.0 : 0.0;
                sw += 1.0;
            }
            int_w = ss * rcp(sw);
        } else {
            int_w = is_int_c;
        }
        float4 ext_raw = cells[EXT_IDX];
        if (ext_raw.y > 0.0 && !isnan(ext_raw.x) && !isinf(ext_raw.x)) {
            ext_med = max(ext_raw.x, 0.0);
        }
        // On exterior pixels (`int_w < 1`), anchor the shaded diffuse floor to the
        // title's pre-exposed sky probe (`cells[SKY_IDX]`, scale passed in `air`)
        // so terrain/walls keep matching the sky-lit irradiance cache on characters
        // even when all sky and sunlit surfaces leave the frame.
        float sky_scale = air;
        if (constant == 0.0 && sky_scale > 0.0) {
            float4 sky_raw = cells[SKY_IDX];
            if (sky_raw.a > 0.0 && !any(isnan(sky_raw.rgb)) && !any(isinf(sky_raw.rgb))) {
                float3 srgb = max(sky_raw.rgb, 0.0);
                float sl = dot(srgb, LUMA);
                if (sl > 1e-5) {
                    if (sl > 8.0) {
                        srgb *= 8.0 * rcp(sl);
                        sl = 8.0;
                    }
                    srgb = lerp(float3(sl, sl, sl), srgb, 0.80);
                    ext_sky_floor = srgb * (sky_scale * open);
                }
            }
        }
    }
#endif
    float3 ext_floor = max(found, ext_sky_floor);
    float3 floor_c = lerp(ext_floor, found, int_w);
    float found_l = max(dot(found, LUMA), 1e-6);
    float ext_floor_l = dot(ext_floor, LUMA);
    float ext_ref = max(max(found_l, ext_med), ext_floor_l);
    float safe_base = lerp(ext_ref, found_l, int_w);
    float bad = probe_garbage_weight(was, was_hi);
    if (bad > 0.0) {
        float was_l = dot(was, LUMA);
        float safe_l = min(was_l, safe_base * 1.25);
        was = lerp(was, float3(safe_l, safe_l, safe_l), bad);
    }
    float int_top = max(found_l * bound, 1e-6);
    float ext_mult = most > 0.0 ? max(bound, 4.0) : 0.0;
    float ext_top = max(ext_ref * ext_mult, 1e-6);
    float top = lerp(ext_top, int_top, int_w);
    float has = dot(was, LUMA);
    if (has > top && has > 1e-6) {
        float ratio = has * rcp(top);
        was *= top * rcp(has);
        // Smoothly neutralize clipped sky-blue leaks on interior surfaces so
        // rooms keep warm/neutral bounce without hard binary cutoffs.
        float excess = smoothstep(1.0, 2.0, ratio);
        float blue_leak = smoothstep(1.15, 1.8, was.b * rcp(max(was.r, 1e-6)));
        float3 warm = found * (top * rcp(found_l));
        was = lerp(was, warm, 0.70 * int_w * excess * blue_leak);
    }
    uint packed = pack(max(was, floor_c));
    if (packed != raw_was) {
        light[p] = packed;
    }
}
#endif
#endif
