// Content-Adaptive Tier-2 VRS Shading-Rate Image generator (16x16 tiles, SM 6.6).
//
// Target: GTX 1660 SUPER (Turing TU116, Tier-2 VRS, 16x16 tiles, Wave32).
// ABI locked with vrs-engine-eng (#129).
//
// At 1120x624 -> 70x39 = 2,730 tiles (1 threadgroup = 8x8 = 64 threads = 2 waves/tile).
// Each thread reads a 2x2 pixel block (4 exact integer Load ops, zero sampler required):
//   - immune to dynamic-resolution (DRS) backing > (width, height) and clamping
//   - immune to cross-pixel NaN/Inf bleed before perceptual mapping
//   - preserves full 1-px Nyquist resolution for power lines, window blinds, foliage, and text
//   - zero extra DRAM bytes vs bilinear 2x2 SampleLevel (exact same 2x2-aligned cache lines)
//
// Build (matches crates/larp-gpu/build.rs):
//   dxc.exe -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_debug -Qstrip_reflect vrs_adaptive.hlsl -Fo vrs_adaptive.dxil
//   dxc.exe -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_debug -Qstrip_reflect -DUSE_DEPTH=1 vrs_adaptive.hlsl -Fo vrs_adaptive_depth.dxil
//
// Root signature (embedded RTS0; create with `device.CreateRootSignature(0, dxil_bytes)`
// matching `crates/larp-gpu/src/ambient_rdna1.rs`):
//   param 0: RootConstants(num32BitConstants=8, b0)         -- shared 32-byte Params struct
//   param 1: DescriptorTable(UAV(u0, DESCRIPTORS|DATA_VOL)) -- R8_UINT shading-rate image
//   param 2: DescriptorTable(SRV(t0, DESCRIPTORS|DATA_VOL)) -- prev-frame HDR/LDR color
//   param 3: DescriptorTable(SRV(t1, DESCRIPTORS|DATA_VOL)) -- optional reversed-Z depth (USE_DEPTH=1 only)
//
// Dispatch:
//   tiles_x = (width  + 15) / 16
//   tiles_y = (height + 15) / 16
//   list.Dispatch(tiles_x, tiles_y, 1)

#ifndef USE_DEPTH
#define USE_DEPTH 0
#endif

#if USE_DEPTH
#define RS_VRS_ADAPTIVE \
    "RootConstants(num32BitConstants=8, b0), " \
    "DescriptorTable(UAV(u0, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE)), " \
    "DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE)), " \
    "DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))"
#else
#define RS_VRS_ADAPTIVE \
    "RootConstants(num32BitConstants=8, b0), " \
    "DescriptorTable(UAV(u0, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE)), " \
    "DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))"
#endif

// Exact DX12 D3D12_SHADING_RATE encodings (d3d12.h) for R8_UINT shading-rate image.
static const uint VRS_1X1 = 0x0u; // D3D12_SHADING_RATE_1X1
static const uint VRS_1X2 = 0x1u; // D3D12_SHADING_RATE_1X2 (keep X fine, coarsen Y)
static const uint VRS_2X1 = 0x4u; // D3D12_SHADING_RATE_2X1 (coarsen X, keep Y fine)
static const uint VRS_2X2 = 0x5u; // D3D12_SHADING_RATE_2X2 (coarsen both axes)

// Optional g_flags bits (0 = default linear HDR input, depth active if USE_DEPTH=1).
static const uint FLAG_INPUT_SRGB    = 1u << 0; // t0 is already gamma-encoded sRGB LDR (not *_SRGB view)
static const uint FLAG_DISABLE_DEPTH = 1u << 1; // skip t1 depth silhouette check at runtime (USE_DEPTH=1)
static const uint FLAG_LOCK_CENTER   = 1u << 2; // force unconditional 1x1 in tight crosshair/character ellipse
static const uint FLAG_NO_HALO       = 1u << 3; // skip 1-px tile-border halo reads

static const float3 REC709_LUMA = float3(0.2126, 0.7152, 0.0722);
static const float  SUM_QUANT   = 16384.0;      // max tile sum 240.0 * 16384 = 3.93M << 2^32
static const float  INV_QUANT   = 1.0 / 16384.0;

cbuffer Params : register(b0) {
    uint  g_width;         // Active render-target width in pixels (e.g. 1120)
    uint  g_height;        // Active render-target height in pixels (e.g. 624)
    float g_thresh_low;    // Mean perceptual derivative threshold (rec. 0.025 quality / 0.035 balanced)
    float g_thresh_high;   // Peak perceptual derivative threshold (rec. 0.085 quality / 0.115 balanced)
    float g_fovea_inner;   // Normalized NDC radius where edge relaxation begins (rec. 0.45)
    float g_fovea_outer;   // Normalized NDC radius where edge relaxation saturates (rec. 1.05)
    float g_max_rate_flag; // <0.5: 1x1 only | <1.5: up to 1x2/2x1 | >=1.5: up to 2x2
    uint  g_flags;         // FLAG_* bitmask (0 = default)
};

RWTexture2D<uint> g_vrs   : register(u0);
Texture2D<float4> g_color : register(t0);
#if USE_DEPTH
Texture2D<float>  g_depth : register(t1);
#endif

// LDS: 784 B (color-only) / 1,560 B (USE_DEPTH=1) -- zero occupancy impact on TU116.
// Indexed strictly by SV_GroupIndex so neighbor reads are invariant to lane swizzling.
groupshared float gs_l00[64];
groupshared float gs_l10[64];
groupshared float gs_l01[64];
groupshared uint  gs_dx_sum;
groupshared uint  gs_dy_sum;
groupshared uint  gs_dx_max;
groupshared uint  gs_dy_max;
#if USE_DEPTH
groupshared float gs_d00[64];
groupshared float gs_d10[64];
groupshared float gs_d01[64];
groupshared uint  gs_dx_dmax;
groupshared uint  gs_dy_dmax;
#endif

float raw_luma(float3 rgb) {
    // D3D12 FMax/FMin returns the non-NaN operand, so clamp maps NaN/-Inf -> 0 and +Inf -> 65000
    // with zero control-flow branches (HLSL 2021 ternary `?:` short-circuits into branches).
    return dot(clamp(rgb, 0.0, 65000.0), REC709_LUMA);
}

float hdr_perceptual(float luma) {
    // Weber-Fechner perceptual Reinhard with 0.005 dark-adaptation floor:
    // maps linear HDR [0, 65000] -> [0.0995, 1.0], keeping shadow/midtone contrast
    // linear-perceptual (0.18 -> 0.520) while bounding specular spikes and suppressing
    // 8-bit / R11G11B10F near-black quantization noise.
    return sqrt((luma + 0.005) * rcp(luma + 0.505));
}

float load_luma(uint2 p, uint2 max_p, bool is_srgb) {
    float luma = raw_luma(g_color.Load(int3(min(p, max_p), 0)).rgb);
    return is_srgb ? saturate(luma) : hdr_perceptual(luma);
}

#if USE_DEPTH
float load_depth(uint2 p, uint2 max_p) {
    return clamp(g_depth.Load(int3(min(p, max_p), 0)), 0.0, 1.0);
}

float depth_rel_diff(float a, float b) {
    // Scale-invariant relative jump for reversed-Z (near=1, far/sky=0):
    // abs(da - db) / max(da, db) == 1 - z_near / z_far. Sky vs sky (0, 0) -> 0.
    return abs(a - b) * rcp(max(max(a, b), 1e-5));
}
#endif

[RootSignature(RS_VRS_ADAPTIVE)]
[WaveSize(32)]
[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint gi : SV_GroupIndex) {
    if (g_width == 0u || g_height == 0u) {
        return;
    }
    uint2 tile_count = (uint2(g_width, g_height) + 15u) >> 4u;
    if (gid.x >= tile_count.x || gid.y >= tile_count.y) {
        return;
    }
    // Threadgroup-uniform early exit when VRS is forced to 1x1 (or NaN max_rate_flag).
    if (!(g_max_rate_flag >= 0.5)) {
        if (gi == 0u) {
            g_vrs[gid.xy] = VRS_1X1;
        }
        return;
    }

    // Clamp active extent against actual SRV dimensions (handles DRS backing > render
    // as well as an unexpectedly smaller or null SRV without false black-border edges).
    uint cw = 0u, ch = 0u;
    g_color.GetDimensions(cw, ch);
    if (cw == 0u || ch == 0u) {
        if (gi == 0u) {
            g_vrs[gid.xy] = VRS_1X1;
        }
        return;
    }

    uint2 eff_c = uint2(min(g_width, cw), min(g_height, ch));
    uint2 max_p = eff_c - 1u;
    uint2 base  = (gid.xy << 4u) + (gtid.xy << 1u);
    bool is_srgb = (g_flags & FLAG_INPUT_SRGB) != 0u;

    // Issue all 4 quad loads back-to-back before perceptual math for max TEX latency hiding.
    float3 c00 = g_color.Load(int3(min(base,                 max_p), 0)).rgb;
    float3 c10 = g_color.Load(int3(min(base + uint2(1u, 0u), max_p), 0)).rgb;
    float3 c01 = g_color.Load(int3(min(base + uint2(0u, 1u), max_p), 0)).rgb;
    float3 c11 = g_color.Load(int3(min(base + uint2(1u, 1u), max_p), 0)).rgb;

    float r00 = raw_luma(c00);
    float r10 = raw_luma(c10);
    float r01 = raw_luma(c01);
    float r11 = raw_luma(c11);

    float l00, l10, l01, l11;
    if (is_srgb) {
        l00 = saturate(r00);
        l10 = saturate(r10);
        l01 = saturate(r01);
        l11 = saturate(r11);
    } else {
        l00 = hdr_perceptual(r00);
        l10 = hdr_perceptual(r10);
        l01 = hdr_perceptual(r01);
        l11 = hdr_perceptual(r11);
    }

    gs_l00[gi] = l00;
    gs_l10[gi] = l10;
    gs_l01[gi] = l01;

#if USE_DEPTH
    bool use_depth = (g_flags & FLAG_DISABLE_DEPTH) == 0u;
    float d00 = 0.0, d10 = 0.0, d01 = 0.0, d11 = 0.0;
    if (use_depth) {
        uint dw = 0u, dh = 0u;
        g_depth.GetDimensions(dw, dh);
        use_depth = (dw > 0u && dh > 0u);
        if (use_depth) {
            uint2 max_d = uint2(min(g_width, dw), min(g_height, dh)) - 1u;
            d00 = load_depth(base,                 max_d);
            d10 = load_depth(base + uint2(1u, 0u), max_d);
            d01 = load_depth(base + uint2(0u, 1u), max_d);
            d11 = load_depth(base + uint2(1u, 1u), max_d);
            gs_d00[gi] = d00;
            gs_d10[gi] = d10;
            gs_d01[gi] = d01;
        }
    }
#endif

    if (gi == 0u) {
        gs_dx_sum = 0u;
        gs_dy_sum = 0u;
        gs_dx_max = 0u;
        gs_dy_max = 0u;
#if USE_DEPTH
        gs_dx_dmax = 0u;
        gs_dy_dmax = 0u;
#endif
    }
    GroupMemoryBarrierWithGroupSync();

    // Intra-quad differences (128 H + 128 V edges per 16x16 tile).
    float hx0 = abs(l10 - l00);
    float hx1 = abs(l11 - l01);
    float vy0 = abs(l01 - l00);
    float vy1 = abs(l11 - l10);
    float dx_sum = hx0 + hx1;
    float dy_sum = vy0 + vy1;
    float dx_max = max(hx0, hx1);
    float dy_max = max(vy0, vy1);

    // Inter-quad interior differences (+112 H + 112 V = exact 240 H + 240 V edges).
    if (gtid.x < 7u) {
        float hx2 = abs(gs_l00[gi + 1u] - l10);
        float hx3 = abs(gs_l01[gi + 1u] - l11);
        dx_sum += hx2 + hx3;
        dx_max = max(dx_max, max(hx2, hx3));
    }
    if (gtid.y < 7u) {
        float vy2 = abs(gs_l00[gi + 8u] - l01);
        float vy3 = abs(gs_l10[gi + 8u] - l11);
        dy_sum += vy2 + vy3;
        dy_max = max(dy_max, max(vy2, vy3));
    }

    // 1-px tile-border halo (peak only) catches sharp edges landing directly on a
    // 16x16 tile seam and cushions 1-px TAA jitter / subtle camera motion.
    if ((g_flags & FLAG_NO_HALO) == 0u) {
        if (gtid.x == 0u && base.x > 0u) {
            float p0 = load_luma(uint2(base.x - 1u, base.y),      max_p, is_srgb);
            float p1 = load_luma(uint2(base.x - 1u, base.y + 1u), max_p, is_srgb);
            dx_max = max(dx_max, max(abs(l00 - p0), abs(l01 - p1)));
        }
        if (gtid.x == 7u && (base.x + 2u) < eff_c.x) {
            float p0 = load_luma(uint2(base.x + 2u, base.y),      max_p, is_srgb);
            float p1 = load_luma(uint2(base.x + 2u, base.y + 1u), max_p, is_srgb);
            dx_max = max(dx_max, max(abs(p0 - l10), abs(p1 - l11)));
        }
        if (gtid.y == 0u && base.y > 0u) {
            float p0 = load_luma(uint2(base.x,      base.y - 1u), max_p, is_srgb);
            float p1 = load_luma(uint2(base.x + 1u, base.y - 1u), max_p, is_srgb);
            dy_max = max(dy_max, max(abs(l00 - p0), abs(l10 - p1)));
        }
        if (gtid.y == 7u && (base.y + 2u) < eff_c.y) {
            float p0 = load_luma(uint2(base.x,      base.y + 2u), max_p, is_srgb);
            float p1 = load_luma(uint2(base.x + 1u, base.y + 2u), max_p, is_srgb);
            dy_max = max(dy_max, max(abs(p0 - l01), abs(p1 - l11)));
        }
    }

    // Wave32 reduction + 2-wave LDS merge (order- and lane-layout-independent).
    float w_dx_sum = WaveActiveSum(dx_sum);
    float w_dy_sum = WaveActiveSum(dy_sum);
    float w_dx_max = max(WaveActiveMax(dx_max), 0.0);
    float w_dy_max = max(WaveActiveMax(dy_max), 0.0);
    bool  is_first = WaveIsFirstLane();

    if (is_first) {
        InterlockedAdd(gs_dx_sum, (uint)(min(w_dx_sum, 1024.0) * SUM_QUANT + 0.5));
        InterlockedAdd(gs_dy_sum, (uint)(min(w_dy_sum, 1024.0) * SUM_QUANT + 0.5));
        // Non-negative finite IEEE-754 floats preserve ordering under unsigned max.
        InterlockedMax(gs_dx_max, asuint(w_dx_max));
        InterlockedMax(gs_dy_max, asuint(w_dy_max));
    }

#if USE_DEPTH
    if (use_depth) {
        float dx_dmax = max(depth_rel_diff(d10, d00), depth_rel_diff(d11, d01));
        float dy_dmax = max(depth_rel_diff(d01, d00), depth_rel_diff(d11, d10));
        if (gtid.x < 7u) {
            dx_dmax = max(dx_dmax, max(depth_rel_diff(gs_d00[gi + 1u], d10),
                                       depth_rel_diff(gs_d01[gi + 1u], d11)));
        }
        if (gtid.y < 7u) {
            dy_dmax = max(dy_dmax, max(depth_rel_diff(gs_d00[gi + 8u], d01),
                                       depth_rel_diff(gs_d10[gi + 8u], d11)));
        }
        float w_dx_dmax = max(WaveActiveMax(dx_dmax), 0.0);
        float w_dy_dmax = max(WaveActiveMax(dy_dmax), 0.0);
        if (is_first) {
            InterlockedMax(gs_dx_dmax, asuint(w_dx_dmax));
            InterlockedMax(gs_dy_dmax, asuint(w_dy_dmax));
        }
    }
#endif

    GroupMemoryBarrierWithGroupSync();

    if (gi != 0u) {
        return;
    }

    // Exact active interior edge counts (handles non-multiple-of-16 edges like 1920x1080).
    uint tile_ox = gid.x << 4u;
    uint tile_oy = gid.y << 4u;
    uint valid_w = (eff_c.x > tile_ox) ? min(eff_c.x - tile_ox, 16u) : 1u;
    uint valid_h = (eff_c.y > tile_oy) ? min(eff_c.y - tile_oy, 16u) : 1u;
    float inv_nx = rcp((float)max((valid_w - 1u) * valid_h, 1u));
    float inv_ny = rcp((float)max(valid_w * (valid_h - 1u), 1u));

    float tile_dx_mean = (float)gs_dx_sum * (INV_QUANT * inv_nx);
    float tile_dy_mean = (float)gs_dy_sum * (INV_QUANT * inv_ny);
    float tile_dx_max  = asfloat(gs_dx_max);
    float tile_dy_max  = asfloat(gs_dy_max);

    // Foveated radial relaxation: 1.0x inside fovea_inner, ramping to 2.0x at fovea_outer.
    float2 tile_px = min(float2(tile_ox, tile_oy) + 8.0, float2(g_width, g_height));
    float2 uv  = tile_px * rcp(float2(g_width, g_height));
    float  r   = length(uv * 2.0 - 1.0); // 0 center, 1 mid-edges, 1.414 corners

    float f_in  = (g_fovea_inner > 0.0) ? min(g_fovea_inner, 2.0) : 0.0;
    float f_out = (g_fovea_outer > f_in + 1e-4) ? min(g_fovea_outer, 2.5) : (f_in + 1e-4);
    float relax = 1.0 + smoothstep(f_in, f_out, r);

    // Tight crosshair / 3rd-person character ellipse (~9.7% of screen, centered at y=0.55).
    float2 dc = (uv - float2(0.50, 0.55)) * float2(1.0 / 0.14, 1.0 / 0.22);
    bool in_char_core = dot(dc, dc) <= 1.0;
    if (in_char_core) {
        relax = min(relax, 0.65);
    }

    // Fail-safe against NaN thresholds (negative threshold forces 1x1).
    float t_low  = isfinite(g_thresh_low)  ? max(g_thresh_low,  0.0) * relax : -1.0;
    float t_high = isfinite(g_thresh_high) ? max(g_thresh_high, 0.0) * relax : -1.0;

    bool keep_x = (tile_dx_mean > t_low) || (tile_dx_max > t_high);
    bool keep_y = (tile_dy_mean > t_low) || (tile_dy_max > t_high);

#if USE_DEPTH
    if (use_depth) {
        // >=20% linear depth silhouette jump (z_far/z_near >= 1.25) keeps that axis fine.
        float t_depth = 0.20 * relax;
        keep_x = keep_x || (asfloat(gs_dx_dmax) > t_depth);
        keep_y = keep_y || (asfloat(gs_dy_dmax) > t_depth);
    }
#endif

    if (in_char_core && ((g_flags & FLAG_LOCK_CENTER) != 0u)) {
        g_vrs[gid.xy] = VRS_1X1;
        return;
    }

    uint rate = VRS_1X1;
    if (!keep_x && !keep_y) {
        if (g_max_rate_flag >= 1.5) {
            rate = VRS_2X2;
        } else {
            // Capped at 1D anisotropic: preserve whichever axis has slightly more gradient.
            rate = (tile_dx_mean >= tile_dy_mean) ? VRS_1X2 : VRS_2X1;
        }
    } else if (keep_x && !keep_y) {
        rate = VRS_1X2;
    } else if (!keep_x && keep_y) {
        rate = VRS_2X1;
    }

    g_vrs[gid.xy] = rate;
}
