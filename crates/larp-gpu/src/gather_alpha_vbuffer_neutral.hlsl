// Neutral miss stub for 36f04a4ed0ad1d9b (compute: GatherAlphaVBuffer_WithFar).
//
// Replaces the 4 TraceRayInline walks when LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1
// under soft-RT miss mode (`LARP_SOFT_RT=1`, `LARP_SOFT_RT_MISS=1`). Not in
// `OCCLUDED_WALKS` (`crates/larp-shader/src/emit/by_hash.rs:665`); no
// `LARP_SOFT_RT_SUN_GI` override.
//
// Derived verbatim from shaders/replace/36f04a4ed0ad1d9b.compute.hlsl (portable
// heap layout: null slot 999999, shared heap-view slot 606783):
//   - Outer bounds: `buf_5_0.Load(21u).x > _115` (L223) and voxel
//     `(_204, _208, _211) < (_183, _193, _203)` from `raw_4_640` (L234-243).
//   - On all-miss (and NaN/Inf ray guards), `_1871 == 0u` (`_1878 == true`),
//     `_1865 == 0xffffffffu` (`_1879 == false`), `_1874 == 0u`, so L2517-2880
//     sets `_2789 = 0x8000u`, RGB = `1.0f` -> packed bytes `255u, 255u`,
//     `_2793 = 10000.0f` (`1176256512u`), `_2933 = 0u`.
//   - Writes:
//       1. `rwbuf_5_256[6*idx + 0..5]` = `0, 0, asfloat(255u), asfloat(255u), 0, 0` (L2867-2877).
//       2. `rwtex3_5_352[uint3(_204, _208, _211)]` = `float4(10000.0f, 0.0f, 0.0f, 10000.0f)` (L2876).
//       3. `rwbuf_5_192[3*idx + 0..2]` = `0xf8003c00u | (bit15)`, `0xfffe03ffu`, `0x0ffff800u` (L3115-3117),
//          where `bit15` (`0x8000u`) is set iff the inside-sphere finite miss path
//          computes `_1468 = uint(10000.0f <= _1464) != 0u` (L2139).
//   - Skipped writes on all-miss:
//       - `rwraw_5_288.InterlockedAdd` (L2896) and `rwbuf_5_320` (L2901): guarded by `!(_1878 || _1879)` (L2882).
//       - `rwbuf_5_224` (L3096): guarded by `31u != _3140` (L3085); site 4 leaves `_3140 == 31u` (L2908, L2919, L3072).

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
cbuffer _57_59 : register(b0, space0)
{
    float4 _59_m0[5] : packoffset(c0);
};

Buffer<float4> heap_Buffer_float4(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer heap_ByteAddressBuffer(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
RWBuffer<float4> heap_RWBuffer_float4(uint i) { RWBuffer<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture3D<float4> heap_RWTexture3D_float4(uint i) { RWTexture3D<float4> r = ResourceDescriptorHeap[i]; return r; }

bool is_finite_bits(uint b)
{
    return (b & 2139095040u) != 2139095040u;
}

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main(uint3 gl_WorkGroupID : SV_GroupID, uint gl_LocalInvocationIndex : SV_GroupIndex)
{
    uint4 _79 = asuint(_59_m0[3u]);
    uint _84 = WaveReadLaneFirst(gl_LocalInvocationIndex);
    uint4 _95 = asuint(_59_m0[1u]);
    uint _96 = _95.y;
    uint _115 = ((gl_WorkGroupID.x + _79.x) << 5u) + (((_84 & 4294967264u) + WaveGetLaneIndex()) % 32u);
    uint _124 = _95.x;

    uint slot_5_0 = asuint(asfloat(table_lists.Load<uint>((_96 >> 5u) << 2u)));
    uint hslot_5_0 = min(slot_5_0, 999999u);
    if (asuint(heap_Buffer_float4(hslot_5_0).Load(21u).x) > _115)
    {
        uint slot_5_160 = asuint(asfloat(table_lists.Load<uint>(((_96 + 160u) >> 5u) << 2u)));
        uint hslot_5_160 = min(slot_5_160, 999999u);
        uint _173 = asuint(heap_Buffer_float4(hslot_5_160).Load(min(_115, 134217727u)).x);

        uint slot_4_640 = asuint(asfloat(table_lists.Load<uint>(((_124 + 640u) >> 5u) << 2u)));
        uint shift_4_640 = asuint(asfloat(view_shifts.Load<uint>((min((min(slot_4_640, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
        uint hslot_4_640 = min(slot_4_640, 999999u);
        ByteAddressBuffer raw_4_640 = heap_ByteAddressBuffer(hslot_4_640);
        uint _183 = asuint(asfloat(raw_4_640.Load<uint>(((1004u + shift_4_640) >> 2u) * 4 + 0)));
        uint _193 = asuint(asfloat(raw_4_640.Load<uint>(((1008u + shift_4_640) >> 2u) * 4 + 0)));
        uint _203 = asuint(asfloat(raw_4_640.Load<uint>(((1012u + shift_4_640) >> 2u) * 4 + 0)));

        uint _204 = 1023u & _173;
        uint _208 = (_173 >> 10u) & 1023u;
        uint _209 = _173 >> 20u;
        uint _211 = _209 & 1023u;
        if (!((_183 <= _204) || ((_193 <= _208) || (_203 <= _211))))
        {
            uint _630 = ((_203 * _208) + _211) + ((_203 * _204) * _193);

            // Preserve exact bit 15 (`_1868` <- `_1468 = uint(10000.0f <= _1464)`, L2139)
            // of `rwbuf_5_192[3*_630]`. It can only be 1 when `_647` is false, the ray
            // origin and direction are finite, and `10000.0f <= _1464`.
            uint slot_5_416 = asuint(asfloat(table_lists.Load<uint>(((_96 + 416u) >> 5u) << 2u)));
            bool _280 = (slot_5_416 >> 31u) != 0u;
            uint _284 = _280 ? (slot_5_416 << 4u) : 0u;
            uint _285 = min((_280 ? 606783u : slot_5_416), 999999u);
            ByteAddressBuffer raw_5_416 = heap_ByteAddressBuffer(_285);
            float _298 = asfloat(raw_5_416.Load<uint>(((min((_284 + 64u), 2147483584u) >> 2u) + 2u) * 4 + 0));
            float _342 = asfloat(raw_4_640.Load<uint>(((1992u + shift_4_640) >> 2u) * 4 + 0));
            uint _633 = (_298 >= 0.0f) ? asuint(_298) : 1176256512u;
            float _1236 = asfloat(_633);

            uint _1868 = 0u;
            // For finite `_342 > 0` and `sqrt(_534) <= _342`, `_1351` is strictly >= `-_342 * 0.01f`
            // (or NaN, which selects `_1236`), so below this threshold `_1464 < 10000.0f` always holds.
            if ((_1236 >= 10000.0f) || ((_342 > 0.0f) && (_1236 >= (10000.0f - (_342 * 0.01f)))))
            {
                float _222 = float(_208);
                float _223 = float(_204);
                float _247 = asfloat(raw_4_640.Load<uint>(((1016u + shift_4_640) >> 2u) * 4 + 0));
                float _256 = asfloat(raw_4_640.Load<uint>(((1020u + shift_4_640) >> 2u) * 4 + 0));
                float _457 = (0.5f + _222) * (1.0f / float(_193));
                float _462 = (0.5f + _223) * (1.0f / float(_183));
                float _471 = mad(_457, -2.0f, 1.0f);
                float _473 = (-1.0f) + exp2(_256 * (0.5f + float(_211)));
                float _475 = mad(_462, 2.0f, -1.0f);
                float _484 = ((_247 == 0.0f) || (_473 == 0.0f)) ? 0.0f : (_247 * _473);

                uint slot_5_128 = asuint(asfloat(table_lists.Load<uint>(((_96 + 128u) >> 5u) << 2u)));
                uint shift_5_128 = asuint(asfloat(view_shifts.Load<uint>((min((min(slot_5_128, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
                ByteAddressBuffer raw_5_128 = heap_ByteAddressBuffer(min(slot_5_128, 999999u));
                float _489 = mad(asfloat(raw_5_128.Load<uint>(((28u + shift_5_128) >> 2u) * 4 + 0)), _475, mad(_471, asfloat(raw_5_128.Load<uint>(((32u + shift_5_128) >> 2u) * 4 + 0)), asfloat(raw_5_128.Load<uint>(((36u + shift_5_128) >> 2u) * 4 + 0))));
                float _490 = mad(asfloat(raw_5_128.Load<uint>(((16u + shift_5_128) >> 2u) * 4 + 0)), _475, mad(_471, asfloat(raw_5_128.Load<uint>(((20u + shift_5_128) >> 2u) * 4 + 0)), asfloat(raw_5_128.Load<uint>(((24u + shift_5_128) >> 2u) * 4 + 0))));
                float _491 = mad(asfloat(raw_5_128.Load<uint>(((40u + shift_5_128) >> 2u) * 4 + 0)), _475, mad(_471, asfloat(raw_5_128.Load<uint>(((44u + shift_5_128) >> 2u) * 4 + 0)), asfloat(raw_5_128.Load<uint>(((48u + shift_5_128) >> 2u) * 4 + 0))));

                bool _495 = _484 == 0.0f;
                float _498 = (_495 || (_489 == 0.0f)) ? 0.0f : (_484 * _489);
                float _503 = (_495 || (_490 == 0.0f)) ? 0.0f : (_484 * _490);
                float _519 = (_495 || (_491 == 0.0f)) ? 0.0f : (_484 * _491);
                bool _514 = _498 == 0.0f;
                float _534 = mad(_519, _519, mad(_503, _503, _514 ? 0.0f : (_498 * _498)));
                if (!(sqrt(_534) > abs(_342)))
                {
                    if (is_finite_bits(asuint(_498)) && is_finite_bits(asuint(_503)) && is_finite_bits(asuint(_519)))
                    {
                        if (_342 <= 0.0f)
                        {
                            // Direction is always finite (indices 0..15), and `_1353 = 0u` (L1755-1757).
                            _1868 = uint(10000.0f <= _1236);
                        }
                        else
                        {
                            uint frame_word = raw_5_416.Load<uint>(((min((_284 + 80u), 2147483584u) >> 2u) + 2u) * 4 + 0);
                            float _347 = float((63u & (frame_word + _209)) & 255u);
                            float _351 = 0.005837149918079376220703125f * mad(5.588237762451171875f, _347, _222);
                            float _439 = frac(mad(0.067110560834407806396484375f, mad(5.588237762451171875f, _347, _223), _351));
                            float _441 = (_439 >= 1.0f) ? 0.999999940395355224609375f : _439;
                            float _454 = frac(52.98291778564453125f * _441);
                            float _456 = (_454 >= 1.0f) ? 0.999999940395355224609375f : _454;
                            uint _477 = uint(16.0f * _456);
                            float _492 = float(reversebits(_477));
                            float _493 = 0.5f + float(_477);
                            float _506 = 2.3283064365386962890625e-10f * _492;
                            float _510 = mad(-0.125f, _493, 1.0f);
                            float _524 = mad((-0.0f) - _510, _510, 1.0f);
                            float _528 = mad(2.3283064365386962890625e-10f, _492, (-0.0f) - trunc(_506));
                            float _591 = (_528 == 0.0f) ? _528 : (_528 - round(_528));
                            float _592 = _591 * 6.283185482025146484375f;
                            float _595 = abs(_591);
                            float _598 = (_595 == 0.25f) ? 0.0f : cos(_592);
                            float _624 = (_595 == 0.5f) ? 0.0f : sin(_592);
                            float _627 = sqrt(max(0.0f, _524));
                            bool _637 = _627 == 0.0f;
                            float _639 = ((_624 == 0.0f) || _637) ? 0.0f : (_624 * _627);
                            float _644 = ((_598 == 0.0f) || _637) ? 0.0f : (_598 * _627);
                            if (is_finite_bits(asuint(_639)) && is_finite_bits(asuint(_644)) && is_finite_bits(asuint(_510)))
                            {
                                float _1345 = (-0.0f) - _534;
                                float _1348 = mad(_519, _510, mad(_503, _644, (_514 || (_639 == 0.0f)) ? 0.0f : (_498 * _639)));
                                float _1351 = sqrt(mad(_1348, _1348, mad(_342, _342, _1345))) - _1348;
                                float _1355 = _1236 - _1351;
                                float _1464 = (0.0f < _1355) ? _1355 : _1236;
                                _1868 = uint(10000.0f <= _1464);
                            }
                        }
                    }
                }
            }

            // 1. rwbuf_5_256: `_1878` sky/miss output (`_2789 = 0x8000u`, `_2870 = 0x3ffu` -> `255u, 255u`).
            uint _2910 = (_630 << 2u) + (_630 << 1u);
            uint slot_5_256 = asuint(asfloat(table_lists.Load<uint>(((_96 + 256u) >> 5u) << 2u)));
            RWBuffer<float4> rwbuf_5_256 = heap_RWBuffer_float4(min(slot_5_256, 999999u));
            rwbuf_5_256[min(_2910, 134217727u)] = 0.0f.xxxx;
            rwbuf_5_256[min((1u | _2910), 134217727u)] = 0.0f.xxxx;
            rwbuf_5_256[min((2u + _2910), 134217727u)] = asfloat(255u).xxxx;
            rwbuf_5_256[min((3u + _2910), 134217727u)] = asfloat(255u).xxxx;
            rwbuf_5_256[min((4u + _2910), 134217727u)] = 0.0f.xxxx;

            // 2. rwtex3_5_352: `_2928 = asfloat(1176256512u) = 10000.0f`.
            uint slot_5_352 = asuint(asfloat(table_lists.Load<uint>(((_96 + 352u) >> 5u) << 2u)));
            heap_RWTexture3D_float4(min(slot_5_352, 999999u))[uint3(_204, _208, _211)] = float4(10000.0f, 0.0f, 0.0f, 10000.0f);
            rwbuf_5_256[min((5u + _2910), 134217727u)] = 0.0f.xxxx;

            // 3. rwbuf_5_192: miss V-buffer sentinel words (L3115-3117).
            uint _3283 = (_630 << 1u) + _630;
            uint slot_5_192 = asuint(asfloat(table_lists.Load<uint>(((_96 + 192u) >> 5u) << 2u)));
            RWBuffer<float4> rwbuf_5_192 = heap_RWBuffer_float4(min(slot_5_192, 999999u));
            rwbuf_5_192[min(_3283, 134217727u)] = asfloat((0u != _1868) ? 0xf800bc00u : 0xf8003c00u).xxxx;
            rwbuf_5_192[min((1u + _3283), 134217727u)] = asfloat(0xfffe03ffu).xxxx;
            rwbuf_5_192[min((2u + _3283), 134217727u)] = asfloat(0x0ffff800u).xxxx;
        }
    }
}
