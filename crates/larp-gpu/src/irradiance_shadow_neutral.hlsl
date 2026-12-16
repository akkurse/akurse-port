// Neutral occluded-sun stub for f607780aa8e502d0 (compute: IrradianceCache_ShadowTrace_WithFar).
//
// Replaces the two TraceRayInline walks when LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1
// under soft-RT miss mode (`LARP_SOFT_RT=1`, `LARP_SOFT_RT_MISS=1`) and
// `LARP_SOFT_RT_SUN_GI` is off. Derived verbatim from
// shaders/replace/f607780aa8e502d0.compute.hlsl (portable heap layout: null slot
// 999999, shared heap-view slot 606783) and `OCCLUDED_WALKS`
// (`crates/larp-shader/src/emit/by_hash.rs`): every in-bounds thread writes
// 0.0f.xxxx (`_724 != 0`) to `rwbuf_5_192`, dropping `groupshared` memory and
// raw-address memory bindings.

ByteAddressBuffer table_lists : register(t252, space1);
cbuffer _36_38 : register(b0, space0)
{
    float4 _38_m0[4] : packoffset(c0);
};

Buffer<float4> heap_Buffer_float4(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer heap_ByteAddressBuffer(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
RWBuffer<float4> heap_RWBuffer_float4(uint i) { RWBuffer<float4> r = ResourceDescriptorHeap[i]; return r; }

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main(uint3 gl_WorkGroupID : SV_GroupID, uint gl_LocalInvocationIndex : SV_GroupIndex)
{
    uint _60 = WaveReadLaneFirst(gl_LocalInvocationIndex);
    uint4 _71 = asuint(_38_m0[1u]);
    uint _72 = _71.y;
    uint _73 = _71.z;
    uint _94 = ((gl_WorkGroupID.x + asuint(_38_m0[3u]).x) << 5u) + (((_60 & 4294967264u) + WaveGetLaneIndex()) % 32u);
    if (asuint(heap_Buffer_float4(min(asuint(asfloat(table_lists.Load<uint>((min((((_72 + 64u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(min(_73, 134217727u)).x) > _94)
    {
        uint out_idx;
        if (_73 != 16u)
        {
            uint _223 = asuint(heap_Buffer_float4(min(asuint(asfloat(table_lists.Load<uint>((min(((_72 >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(min(_94, 134217727u)).x);
            uint _228 = 268435455u & _223;
            uint _229 = _223 >> 29u;
            uint _549 = min((((_72 + 224u) >> 5u) << 2u), 2147483584u);
            uint _729 = asuint(asfloat(table_lists.Load<uint>((_549 >> 2u) * 4 + 0)));
            bool _731 = (_729 >> 31u) != 0u;
            uint _735 = min((_731 ? 606783u : _729), 999999u);
            uint stride = asuint(asfloat(heap_ByteAddressBuffer(_735).Load<uint>(((min(((_731 ? (_729 << 4u) : 0u) + 16u), 2147483584u) >> 2u) + 1u) * 4 + 0)));
            out_idx = (stride * _229) + _228;
        }
        else
        {
            // Original divides `_137` into quotient `_229` and remainder `_228`
            // by `stride` and indexes `stride * _229 + _228 == _137` (mod 2^32).
            out_idx = asuint(heap_Buffer_float4(min(asuint(asfloat(table_lists.Load<uint>((min((((_72 + 160u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(min(_94, 134217727u)).x);
        }
        heap_RWBuffer_float4(min(asuint(asfloat(table_lists.Load<uint>((min((((_72 + 192u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u))[min(out_idx, 134217727u)] = 0.0f.xxxx;
    }
}
