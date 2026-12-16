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

#define RS "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define RS_ST "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE))"
#define RS_SKY "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE)), UAV(u1), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)"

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
#define POINTS (PX * PY)
#define AVG_BASE (POINTS * 3)

cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float jump;
    float fresh; float dt;
};

Texture2D<float> depth : register(t0);
RWStructuredBuffer<float4> cells : register(u1);
RWStructuredBuffer<float4> points : register(u2);

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

float3 seen_fast(int2 p, int2 max_p, float2 inv_size, float2 proj) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), max_p), 0));
    float z = min(near * rcp(max(d, 1e-7)), 1000.0);
    float2 ndc = (float2(p) + 0.5) * inv_size * 2.0 - 1.0;
    return float3(ndc * proj * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);

[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    if (at.x >= CX || at.y >= CY) return;
    uint w, h;
    radiance.GetDimensions(w, h);
    uint2 max_p = uint2(max(w, 1u) - 1u, max(h, 1u) - 1u);
    float2 cell_scale = float2(w, h) * float2(1.0 / float(CX), 1.0 / float(CY));
    static const float INV_TAPS = 1.0 / float(KEEP_TAPS);
    static const float INV_KNEE = 1.0 / 4.5;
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
    uint idx = at.y * CX + at.x;
    float4 prev = cells[idx];
    bool first = cells[CELLS].a <= 0.002 || any(isnan(prev.rgb)) || any(isinf(prev.rgb));
    float cell_follow = clamp(1.0 - exp(-dt * (1.0 / 0.12)), 0.01, 0.50);
    float3 smoothed = first ? now_rgb : lerp(prev.rgb, now_rgb, cell_follow);
    float sm_luma = max(dot(smoothed, LUMA), 1e-4);
    cells[idx] = float4(smoothed, log2(sm_luma + 0.02));
}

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

#ifdef PLACE
[RootSignature(RS)]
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

#if defined(REFLECT) || defined(RAISE) || defined(AIR) || defined(TALLY_EXT)
// Continuous [0, 1] desaturation weight for extreme RT-off probe/reflection/air
// chroma garbage (neon magenta/violet/green/cyan/lime). Uses only smoothstep
// (never hard binary cutoffs, and callers never zero finite luminance) so
// shaded blue-sky surfaces, red-brick + sky bounce, and foliage cannot snap
// or flicker into dark neutral blotches on temporal resolve noise.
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

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);

[RootSignature(RS)]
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
    float bad = probe_garbage_weight(c, hi);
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

#ifdef SAMPLE_SKY
TextureCube<float3> sky_probe : register(t1);
SamplerState sky_samp : register(s0);
groupshared uint gs_sbins[32];
groupshared float gs_stop;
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

#if defined(RAISE) || defined(TALLY_EXT)
float3 unpack(uint v) {
    return float3(v & 511u, (v >> 9u) & 511u, (v >> 18u) & 511u) * exp2(float(v >> 27u) - 24.0);
}

float3 scrub3(float3 v) {
    return float3(
        (isnan(v.x) || isinf(v.x)) ? 0.0 : max(v.x, 0.0),
        (isnan(v.y) || isinf(v.y)) ? 0.0 : max(v.y, 0.0),
        (isnan(v.z) || isinf(v.z)) ? 0.0 : max(v.z, 0.0)
    );
}
#endif

#ifdef TALLY_EXT
RWTexture2D<uint> light : register(u0);
Texture2D<uint2> stencil : register(t1);
groupshared uint gs_bins[32];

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

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
#ifdef USE_STENCIL
Texture2D<uint2> stencil : register(t1);
#endif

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
