// Fixed-Foveated Tier-2 VRS Shading-Rate Image fallback (0 SRVs, 16x16 tiles, SM 6.6).
//
// Target: GTX 1660 SUPER (Turing TU116, Tier-2 VRS, 16x16 tiles, Wave32).
// ABI locked with vrs-engine-eng (#129).
// Lets vrs-engine-eng validate Tier-2 VRS immediately before wiring a prev-frame
// color SRV. Only needs to be re-dispatched when render resolution or tuning changes.
// At 1120x624 -> 70x39 = 2,730 tiles -> Dispatch(9, 10, 1) = 90 Wave32 groups (~2 us).
//
// Build (matches crates/larp-gpu/build.rs):
//   dxc.exe -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_debug -Qstrip_reflect vrs_foveated.hlsl -Fo vrs_foveated.dxil
//
// Root signature (embedded RTS0; create with `device.CreateRootSignature(0, dxil_bytes)`):
//   param 0: RootConstants(num32BitConstants=8, b0)         -- identical 32-byte Params struct
//   param 1: DescriptorTable(UAV(u0, DESCRIPTORS|DATA_VOL)) -- R8_UINT shading-rate image
//
// Dispatch:
//   tiles_x = (width  + 15) / 16
//   tiles_y = (height + 15) / 16
//   list.Dispatch((tiles_x + 7) / 8, (tiles_y + 3) / 4, 1)

#define RS_VRS_FOVEATED \
    "RootConstants(num32BitConstants=8, b0), " \
    "DescriptorTable(UAV(u0, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))"

// Exact DX12 D3D12_SHADING_RATE encodings (d3d12.h) for R8_UINT shading-rate image.
static const uint VRS_1X1 = 0x0u; // D3D12_SHADING_RATE_1X1
static const uint VRS_1X2 = 0x1u; // D3D12_SHADING_RATE_1X2
static const uint VRS_2X1 = 0x4u; // D3D12_SHADING_RATE_2X1
static const uint VRS_2X2 = 0x5u; // D3D12_SHADING_RATE_2X2

static const uint FLAG_LOCK_CENTER = 1u << 2; // protect tight crosshair/character ellipse (y=0.55)

// Shares exact byte layout with vrs_adaptive.hlsl; thresh_low/thresh_high are ignored here.
cbuffer Params : register(b0) {
    uint  g_width;         // Active render-target width in pixels (e.g. 1120)
    uint  g_height;        // Active render-target height in pixels (e.g. 624)
    float g_thresh_low;    // Unused in foveated fallback
    float g_thresh_high;   // Unused in foveated fallback
    float g_fovea_inner;   // 1x1 inner ellipse radius (rec. 0.55 quality / 0.45 balanced)
    float g_fovea_outer;   // 2x2 outer ellipse radius (rec. 1.05 quality / 0.90 balanced)
    float g_max_rate_flag; // <0.5: 1x1 only | <1.5: up to 1x2/2x1 | >=1.5: up to 2x2
    uint  g_flags;         // FLAG_* bitmask (0 = default)
};

RWTexture2D<uint> g_vrs : register(u0);

[RootSignature(RS_VRS_FOVEATED)]
[WaveSize(32)]
[numthreads(8, 4, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    if (g_width == 0u || g_height == 0u) {
        return;
    }
    uint2 tile_count = (uint2(g_width, g_height) + 15u) >> 4u;
    if (dtid.x >= tile_count.x || dtid.y >= tile_count.y) {
        return;
    }

    if (!(g_max_rate_flag >= 0.5)) {
        g_vrs[dtid.xy] = VRS_1X1;
        return;
    }

    float2 tile_px = min(float2(dtid.xy << 4u) + 8.0, float2(g_width, g_height));
    float2 uv  = tile_px * rcp(float2(g_width, g_height));
    float2 ndc = uv * 2.0 - 1.0; // [-1, 1]^2
    float  r   = length(ndc);    // 0 center, 1 mid-edges, 1.414 corners

    float f_in  = (g_fovea_inner > 0.0) ? min(g_fovea_inner, 2.0) : 0.0;
    float f_out = (g_fovea_outer > f_in + 1e-4) ? min(g_fovea_outer, 2.5) : (f_in + 1e-4);

    if (r <= f_in) {
        g_vrs[dtid.xy] = VRS_1X1;
        return;
    }

    if ((g_flags & FLAG_LOCK_CENTER) != 0u) {
        float2 dc = (uv - float2(0.50, 0.55)) * float2(1.0 / 0.14, 1.0 / 0.22);
        if (dot(dc, dc) <= 1.0) {
            g_vrs[dtid.xy] = VRS_1X1;
            return;
        }
    }

    // Radial-tangential anisotropic mid-ring (Turing FFR convention):
    // side bands coarsen horizontally (2x1), top/bottom bands coarsen vertically (1x2).
    uint mid_rate = (abs(ndc.x) > abs(ndc.y)) ? VRS_2X1 : VRS_1X2;
    if (r > f_out && g_max_rate_flag >= 1.5) {
        g_vrs[dtid.xy] = VRS_2X2;
    } else {
        g_vrs[dtid.xy] = mid_rate;
    }
}
