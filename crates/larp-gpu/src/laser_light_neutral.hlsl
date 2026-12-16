// Neutral miss stub for 32ed072b9f845048 (compute: LaserLightShadowRaytracing).
//
// Replaces the TraceRayInline walk when LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1
// under soft-RT miss mode (`LARP_SOFT_RT=1`, `LARP_SOFT_RT_MISS=1`). Derived
// verbatim from shaders/replace/32ed072b9f845048.compute.hlsl: both the
// inactive-bit branch and a ray miss unconditionally store 0x7f7fffff
// (2139095039u, FLT_MAX) at `tid * 8` (plus `view_shifts`).

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
cbuffer _36_38 : register(b0, space0)
{
    float4 _38_m0[2] : packoffset(c0);
};

RWByteAddressBuffer heap_RWByteAddressBuffer(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main(uint3 gl_WorkGroupID : SV_GroupID, uint gl_LocalInvocationIndex : SV_GroupIndex)
{
    uint4 _51 = asuint(_38_m0[1u]);
    uint _56 = WaveReadLaneFirst(gl_LocalInvocationIndex);
    uint _64 = _51.y;
    uint _67 = ((gl_WorkGroupID.x + _51.z) << 5u) + (((_56 & 4294967264u) + WaveGetLaneIndex()) % 32u);
    uint _265 = _67 * 8u;
    uint _271 = asuint(asfloat(table_lists.Load<uint>((min((((_64 + 64u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint _279 = asuint(asfloat(view_shifts.Load<uint>((min((min(_271, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint _280 = _265 + _279;
    uint _283 = min(_271, 999999u);
    heap_RWByteAddressBuffer(_283).Store<uint>((min(((_280 < _279) ? _265 : _280), 2147483584u) >> 2u) * 4 + 0, 2139095039u);
}
