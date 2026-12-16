// Neutral miss stub for b58eb3ca6ee46427 (compute: IrradianceCache_GatherVBuffer_WithFar).
//
// Replaces the 8 TraceRayInline / software-BVH walks when
// LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1 under soft-RT miss mode
// (`LARP_SOFT_RT=1`, `LARP_SOFT_RT_MISS=1`). Not listed in `OCCLUDED_WALKS`
// (`crates/larp-shader/src/emit/by_hash.rs:665`), so independent of
// `LARP_SOFT_RT_SUN_GI`.
//
// Derived verbatim from shaders/replace/b58eb3ca6ee46427.compute.hlsl
// (portable heap layout: null slot 999999, shared heap-view slot 606783):
// - On all-miss across Phase 1 (sites 1, 2, 5+8) and Phase 2 (sites 3, 4+6),
//   every branch (including NaN/Inf guards) converges with _2700=0xffffffff
//   (_2716=true), _4087=31u, _4088=0u, _4090=0u, _4091=0u, _4094=0xbf800000
//   (-1.0f), _4095=_4097=_4098=_4103=0xffffffff, _4096=_4099=_4100=_4101=0u,
//   _4113=0xbf800000, _4114=0u, skipping rwbuf_5_256 (L6932), rwbuf_5_416
//   (L6947), rwraw_5_384 (L7399), site 7, rwraw_5_352 (L7628), rwbuf_5_448
//   (L7672), and rwbuf_5_256 (L8060).
// - `_4626 == true` (L7009) with `_4091 == 0u` (L7014) takes the sky-miss branch
//   (L7315-7326): _5531=0u, _5533=_5534=_5536=1.0f, _5535=1176256512u
//   (10000.0f), _5537=32768u -> _5601=255u, _5603=255u written to rwbuf_5_320
//   (L7351-7360) and 10000.0f written to rwtex_5_480 + 1 px octahedral borders
//   (L8151-8185). WaveActiveSum(_5531) == 0 skips rwraw_5_288 (L8111-8122).
// - rwbuf_5_224 (L8145-8152) receives 0xf8003c00u | (bit15 from _4089),
//   0xfffe03ffu, and 0x0ffff800u. `_4089` (L1112, L3644, L6068, L6416) is 1u
//   only when a finite ray in site 1, 5+8, or 4+6 ends with `10000.0f <= tmax`;
//   computed bit-exactly only when the fast bound check cannot prove it 0u.

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
cbuffer _58_60 : register(b0, space0)
{
    float4 _60_m0[5] : packoffset(c0);
};

Buffer<float4> heap_Buffer_float4(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer heap_ByteAddressBuffer(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
RWBuffer<float4> heap_RWBuffer_float4(uint i) { RWBuffer<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> heap_RWTexture2D_float4(uint i) { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> heap_Texture2D_float4(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

uint read_shift(uint slot)
{
    return view_shifts.Load<uint>((min((min(slot, 2097151u) << 2u), 2147483584u) >> 2u) * 4u);
}

// High 32 bits of 32x32->64 unsigned product without requiring Int64ShaderOps.
uint mulhi_u32(uint a, uint b)
{
    uint a0 = a & 65535u;
    uint a1 = a >> 16u;
    uint b0 = b & 65535u;
    uint b1 = b >> 16u;
    uint p00 = a0 * b0;
    uint p01 = a0 * b1;
    uint p10 = a1 * b0;
    uint p11 = a1 * b1;
    uint mid = (p00 >> 16u) + (p01 & 65535u) + (p10 & 65535u);
    return p11 + (p01 >> 16u) + (p10 >> 16u) + (mid >> 16u);
}

// Matches v_cmp_class_f32 masks 3u (sNaN/qNaN) | 516u (-Inf/+Inf).
bool is_nonfinite(uint bits)
{
    return (bits & 2139095040u) == 2139095040u;
}

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main(uint3 gl_WorkGroupID : SV_GroupID, uint gl_LocalInvocationIndex : SV_GroupIndex)
{
    uint4 _80 = asuint(_60_m0[3u]);
    uint _82 = gl_WorkGroupID.x + _80.x;
    uint _85 = WaveReadLaneFirst(gl_LocalInvocationIndex);
    uint4 _96 = asuint(_60_m0[1u]);
    uint _97 = _96.y;
    uint _117 = _96.x;
    uint _142 = ((_82 << 5u) & 32u) + (((_85 & 4294967264u) + WaveGetLaneIndex()) % 32u);

    uint slot_5_0 = table_lists.Load<uint>((_97 >> 5u) << 2u);
    float4 _170 = heap_Buffer_float4(min(slot_5_0, 999999u)).Load(min((_82 >> 1u), 134217727u));
    uint _261 = asuint(_170.x);
    uint _262 = asuint(_170.y);

    uint _513 = 7u & _142;
    uint _525 = _142 >> 3u;

    // Exact bit 15 (`_4089`, L6416 / L8145) of rwbuf_5_224 word 0.
    uint slot_4_640 = table_lists.Load<uint>(((_117 + 640u) >> 5u) << 2u);
    uint shift_4_640 = read_shift(slot_4_640);
    ByteAddressBuffer raw_4_640 = heap_ByteAddressBuffer(min(slot_4_640, 999999u));
    uint _185 = raw_4_640.Load<uint>(((1420u + shift_4_640) >> 2u) * 4u);
    uint _195 = raw_4_640.Load<uint>(((1424u + shift_4_640) >> 2u) * 4u);

    uint _232 = _195 * _185;
    float _236 = 1.0f / float(_195);
    float _238 = 1.0f / float(_232);
    float _252 = 1.0f / float(_185);
    uint _249 = uint(4294966784.0f * _238);
    uint _278 = uint(4294966784.0f * _236);
    uint _305 = uint(4294966784.0f * _252);

    uint _263 = _261 & 268435455u;
    uint _265 = _261 >> 29u;
    uint _271 = mulhi_u32(_263, _249 + mulhi_u32(_249, (0u - _232) * _249));
    uint _274 = _263 - (_271 * _232);
    bool _275 = _232 <= _274;
    uint _276 = _275 ? (_271 + 1u) : _271;
    uint _285 = (_232 <= (_275 ? (_274 - _232) : _274)) ? (_276 + 1u) : _276;

    uint _298 = mulhi_u32(_263, _278 + mulhi_u32(_278, (0u - _195) * _278));
    uint _300 = _263 - (_298 * _195);
    bool _302 = _195 <= _300;
    uint _303 = _302 ? (_298 + 1u) : _298;
    uint _306 = _302 ? (_300 - _195) : _300;
    bool _308 = _195 <= _306;
    uint _310 = _308 ? (_303 + 1u) : _303;

    uint _331 = _310 - (mulhi_u32(_310, _305 + mulhi_u32(_305, (0u - _185) * _305)) * _185);
    uint _337 = (_185 <= _331) ? (_331 - _185) : _331;
    uint _340 = (_185 <= _337) ? (_337 - _185) : _337;
    uint _343 = _308 ? (_306 - _195) : _306;

    uint slot_5_544 = table_lists.Load<uint>(((_97 + 544u) >> 5u) << 2u);
    bool _483 = (slot_5_544 >> 31u) != 0u;
    uint _486 = _483 ? (slot_5_544 << 4u) : 0u;
    ByteAddressBuffer raw_5_544 = heap_ByteAddressBuffer(min((_483 ? 606783u : slot_5_544), 999999u));

    uint _619 = min((_486 + 64u), 2147483584u) >> 2u;
    float _629 = asfloat(raw_5_544.Load<uint>(_619 * 4u));
    uint _632 = raw_5_544.Load<uint>((_619 + 1u) * 4u);
    float _631 = asfloat(_632);
    uint _683 = asuint(min(20.0f, _631));

    uint _585 = (_265 + 25u) << 4u;
    uint _665 = raw_5_544.Load<uint>((min((_486 + (_585 & 4294967292u)), 2147483584u) >> 2u) * 4u) + _285;
    uint _666 = raw_5_544.Load<uint>((min((_486 + ((_585 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4u) + _340;
    uint _667 = raw_5_544.Load<uint>((min((_486 + ((_585 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4u) + _343;

    bool in_prev_grid = false;
    if ((int((_665 | _666) | _667) >= 0) && !((_185 <= _665) || ((_185 <= _666) || (_195 <= _667))))
    {
        if (_265 == 0u)
        {
            in_prev_grid = true;
        }
        else
        {
            uint _710 = _185 >> 2u;
            uint _711 = _195 >> 2u;
            bool in_inner = false;
            if (!((_710 >= _665) || ((_710 >= _666) || (_711 >= _667))))
            {
                uint _719 = (_710 * 3u) + 4294967295u;
                in_inner = (_719 > _665) && ((_719 > _666) && (((_711 * 3u) + 4294967295u) > _667));
            }
            in_prev_grid = !in_inner;
        }
    }

    uint _831 = _683;
    if (in_prev_grid)
    {
        uint slot_4_64 = table_lists.Load<uint>(((_117 + 64u) >> 5u) << 2u);
        uint cascade_stride = raw_5_544.Load<uint>(((min((_486 + 16u), 2147483584u) >> 2u) + 1u) * 4u);
        uint cell_idx = (((_195 * _666) + _667) + ((_195 * _665) * _185)) + (cascade_stride * _265);
        uint _783 = asuint(heap_Buffer_float4(min(slot_4_64, 999999u)).Load(min(cell_idx, 134217727u)).x);
        if ((_783 & 536870912u) == 0u)
        {
            uint slot_4_1984 = table_lists.Load<uint>(((_117 + 1984u) >> 5u) << 2u);
            uint px = (1u | ((_783 & 127u) * 10u)) + _513;
            uint py = (1u | (((_783 >> 7u) & 1023u) * 10u)) + _525;
            float _818 = heap_Texture2D_float4(min(slot_4_1984, 999999u)).Load(int3(int(px), int(py), 0)).x;
            float _822 = (_818 == 0.0f) ? 0.0f : (1.10000002384185791015625f * _818);
            uint _825 = _632 | asuint(_822);
            _831 = asuint(((_825 & 2147483647u) == 0u) ? asfloat(_825) : min(_631, _822));
        }
    }

    float _855 = asfloat(raw_4_640.Load<uint>(((1992u + shift_4_640) >> 2u) * 4u));
    uint _929 = (0.0f <= asfloat(_831)) ? _831 : 1176256512u;
    uint _2730 = (_629 >= 0.0f) ? asuint(_629) : 1176256512u;

    uint _4089 = 0u;
    if (!((asfloat(_929) < 9000.0f) && (asfloat(_2730) < 9000.0f) && (abs(_855) < 10000.0f)))
    {
        uint _344 = _265 << 4u;
        uint _346 = _344 + 1428u;
        float _384 = asfloat(raw_4_640.Load<uint>(((_346 + 12u + shift_4_640) >> 2u) * 4u));
        float _326 = (0.5f + float(_285)) * _252;
        float _396 = (0.5f + float(_340)) * _252;
        float _400 = (0.5f + float(_343)) * _236;
        float _406 = mad(_384, mad(_396, 2.0f, -1.0f), asfloat(raw_4_640.Load<uint>(((_346 + 4u + shift_4_640) >> 2u) * 4u)));
        float _408 = mad(_384, mad(_326, 2.0f, -1.0f), asfloat(raw_4_640.Load<uint>(((_346 + shift_4_640) >> 2u) * 4u)));
        float _410 = mad(asfloat(raw_4_640.Load<uint>(((_344 + 1520u + shift_4_640) >> 2u) * 4u)), mad(_400, 2.0f, -1.0f), asfloat(raw_4_640.Load<uint>(((_346 + 8u + shift_4_640) >> 2u) * 4u)));
        uint _407 = asuint(_406);
        uint _409 = asuint(_408);
        uint _411 = asuint(_410);

        uint slot_5_512 = table_lists.Load<uint>(((_97 + 512u) >> 5u) << 2u);
        bool _207 = (slot_5_512 >> 31u) != 0u;
        ByteAddressBuffer raw_5_512 = heap_ByteAddressBuffer(min((_207 ? 606783u : slot_5_512), 999999u));
        uint _217 = min(((_207 ? (slot_5_512 << 4u) : 0u) + 192u), 2147483584u) >> 2u;
        float3 _228 = asfloat(uint3(
            raw_5_512.Load<uint>(_217 * 4u),
            raw_5_512.Load<uint>((_217 + 1u) * 4u),
            raw_5_512.Load<uint>((_217 + 2u) * 4u)));

        uint _160 = (_142 * 12616645u) + 1013904223u;
        uint _435 = 1013904223u + ((asuint(floor(((-0.25f) + _406) - _228.y)) & 16777215u) * 12616645u);
        uint _442 = ((_435 & 16777215u) * (_160 & 16777215u)) + (1013904223u + ((asuint(floor(((-0.25f) + _408) - _228.x)) & 16777215u) * 12616645u));
        uint _443 = 1013904223u + ((asuint(floor(((-0.25f) + _410) - _228.z)) & 16777215u) * 12616645u);
        uint _460 = _442 & 16777215u;
        uint _464 = (_460 * (_443 & 16777215u)) + _435;
        uint _467 = _464 & 16777215u;
        uint _469 = (_460 * _467) + _443;
        float _497 = asfloat(raw_5_544.Load<uint>(((min(_486, 2147483584u) >> 2u) + 2u) * 4u));
        uint _501 = (_467 * (_469 & 16777215u)) + _160;
        uint _503 = (_464 >> 12u) ^ _464;
        uint _512 = ((_503 & 16777215u) * (((_501 >> 12u) ^ _501) & 16777215u)) + ((_442 >> 12u) ^ _442);
        uint _512b = ((_512 & 16777215u) * (((_469 >> 12u) ^ _469) & 16777215u)) + _503;

        float _538 = mad(0.25f, mad(_497, mad(5.9604644775390625e-08f, float(16777215u & _512), -0.5f), 0.5f + float(_513)), -1.0f);
        float _541 = mad(0.25f, mad(_497, mad(5.9604644775390625e-08f, float(16777215u & _512b), -0.5f), 0.5f + float(_525)), -1.0f);
        uint _545 = 2147483647u & asuint(_538);
        float _549 = (1.0f - abs(_538)) - abs(_541);
        float _551 = 1.0f - abs(_549);
        bool _554 = (0.0f < _551) || (0.0f > _551);
        float _555 = 1.0f / _551;
        float _560 = asfloat(2147483647u & asuint(_541)) - asfloat(_545);
        float _568 = asfloat(_554 ? asuint(mad(_560, _555, 1.0f)) : 0u);
        float _575 = asfloat(_554 ? asuint(0.785398185253143310546875f * _568) : 0u);
        float _576 = 0.15915493667125701904296875f * _575;
        float _582 = (-0.0f) - _551;
        float _615 = sqrt(mad(_582, _551, 2.0f));
        float _634 = mad(_575, 0.15915493667125701904296875f, (-0.0f) - trunc(_576));
        float _635 = mad(_582, _551, 1.0f);
        float _640 = (_634 == 0.0f) ? _634 : (_634 - round(_634));
        float _641 = _640 * 6.283185482025146484375f;
        float _644 = abs(_640);
        float _646 = (_644 == 0.25f) ? 0.0f : cos(_641);
        float _651 = (_644 == 0.5f) ? 0.0f : sin(_641);
        float _656 = (0.0f > _549) ? ((-0.0f) - abs(_635)) : asfloat(2147483647u & asuint(_635));
        float _663 = ((_615 == 0.0f) || (_551 == 0.0f)) ? 0.0f : (_615 * _551);
        float _672 = (0.0f > _538) ? ((-0.0f) - abs(_646)) : asfloat(2147483647u & asuint(_646));
        float _689 = ((_672 == 0.0f) || (_663 == 0.0f)) ? 0.0f : (_672 * _663);
        float _695 = (0.0f > _541) ? ((-0.0f) - abs(_651)) : asfloat(2147483647u & asuint(_651));
        float _699 = ((_695 == 0.0f) || (_663 == 0.0f)) ? 0.0f : (_695 * _663);

        uint _657 = asuint(_656);
        uint _690 = asuint(_689);
        uint _700 = asuint(_699);
        bool dir_finite = !is_nonfinite(_700) && !is_nonfinite(_690) && !is_nonfinite(_657);

        uint _2697 = 0u;
        if (dir_finite && !is_nonfinite(_409) && !is_nonfinite(_407) && !is_nonfinite(_411))
        {
            if (int(_261) >= 0)
            {
                _2697 = uint(10000.0f <= asfloat(_929));
            }
            else
            {
                bool _933 = _406 == 0.0f;
                float _936 = mad(_410, _410, mad(_408, _408, _933 ? 0.0f : (_406 * _406)));
                if (!(sqrt(_936) > abs(_855)))
                {
                    float _1177 = 0.0f;
                    if (_855 > 0.0f)
                    {
                        float _1171 = mad(_410, _656, mad(_408, _689, (_933 || (_699 == 0.0f)) ? 0.0f : (_406 * _699)));
                        _1177 = sqrt(mad(_1171, _1171, mad(_855, _855, (-0.0f) - _936))) - _1171;
                    }
                    float _1178 = asfloat(_929) - _1177;
                    float _1295 = (0.0f < _1178) ? _1178 : asfloat(_929);
                    _2697 = uint(10000.0f <= _1295);
                }
            }
        }

        uint _4071 = 0u;
        float _2717 = asfloat(_929);
        float _2721 = (_2717 == 0.0f) ? 0.0f : (0.89999997615814208984375f * _2717);
        float _2724 = mad(_2721, _699, _406);
        float _2726 = mad(_2721, _689, _408);
        float _2728 = mad(_2721, _656, _410);
        float _2801 = mad(_2728, _2728, mad(_2726, _2726, (_2724 == 0.0f) ? 0.0f : (_2724 * _2724)));
        if (dir_finite && !(sqrt(_2801) > abs(_855)) && !is_nonfinite(asuint(_2726)) && !is_nonfinite(asuint(_2724)) && !is_nonfinite(asuint(_2728)))
        {
            float _3549 = 0.0f;
            if (_855 > 0.0f)
            {
                float _3543 = mad(_2728, _656, mad(_2726, _689, ((_2724 == 0.0f) || (_699 == 0.0f)) ? 0.0f : (_2724 * _699)));
                _3549 = sqrt(mad(_3543, _3543, mad(_855, _855, (-0.0f) - _2801))) - _3543;
            }
            float _3550 = asfloat(_2730) - _3549;
            float _3663 = (0.0f < _3550) ? _3550 : asfloat(_2730);
            _4071 = uint(10000.0f <= _3663);
        }

        _4089 = (0u != _4071) ? _4071 : _2697;
    }

    uint ray_idx = (_262 << 6u) + _142;

    // 1. rwbuf_5_320 (L7351-7360): sky-miss output (_5601 = 255u, _5603 = 255u).
    uint _5600 = (ray_idx << 2u) + (ray_idx << 1u);
    uint slot_5_320 = table_lists.Load<uint>(((_97 + 320u) >> 5u) << 2u);
    RWBuffer<float4> rwbuf_5_320 = heap_RWBuffer_float4(min(slot_5_320, 999999u));
    rwbuf_5_320[min(_5600, 134217727u)] = 0.0f.xxxx;
    rwbuf_5_320[min((1u | _5600), 134217727u)] = 0.0f.xxxx;
    rwbuf_5_320[min((2u + _5600), 134217727u)] = asfloat(255u).xxxx;
    rwbuf_5_320[min((3u + _5600), 134217727u)] = asfloat(255u).xxxx;
    rwbuf_5_320[min((4u + _5600), 134217727u)] = 0.0f.xxxx;
    rwbuf_5_320[min((5u + _5600), 134217727u)] = 0.0f.xxxx;

    // 2. rwbuf_5_224 (L8145-8152): miss V-buffer sentinel words.
    //    word0 = 0xf8003c00u | ((0u != _4089) ? 0x8000u : 0u)
    //    word1 = 0xfffe03ffu
    //    word2 = 0x0ffff800u
    uint _7036 = (ray_idx << 1u) + ray_idx;
    uint slot_5_224 = table_lists.Load<uint>(((_97 + 224u) >> 5u) << 2u);
    RWBuffer<float4> rwbuf_5_224 = heap_RWBuffer_float4(min(slot_5_224, 999999u));
    rwbuf_5_224[min(_7036, 134217727u)] = asfloat(4160764928u | ((0u != _4089) ? 32768u : 0u)).xxxx;
    rwbuf_5_224[min((1u + _7036), 134217727u)] = asfloat(4294837247u).xxxx;
    rwbuf_5_224[min((2u + _7036), 134217727u)] = asfloat(268433408u).xxxx;

    // 3. rwtex_5_480 (L8151-8185): 8x8 probe atlas texel + 1 px octahedral borders = 10000.0f.
    uint _7027 = (_262 & 127u) * 10u;
    uint _7039 = 1u | _7027;
    uint _7042 = (_262 >> 7u) * 10u;
    uint _7043 = _7042 | 1u;
    float4 miss_depth = float4(asfloat(1176256512u), 0.0f, 0.0f, 0.0f);
    uint slot_5_480 = table_lists.Load<uint>(((_97 + 480u) >> 5u) << 2u);
    RWTexture2D<float4> rwtex_5_480 = heap_RWTexture2D_float4(min(slot_5_480, 999999u));
    rwtex_5_480[uint2(_7039 + _513, _7043 + _525)] = miss_depth;
    if (0u == _513)
    {
        rwtex_5_480[uint2(_7027, _7043 + (7u - _525))] = miss_depth;
        if (0u == _525)
        {
            rwtex_5_480[uint2(8u + _7039, _7043 + 8u)] = miss_depth;
        }
        if (7u == _525)
        {
            rwtex_5_480[uint2(8u + _7039, _7042)] = miss_depth;
        }
    }
    bool _7115 = 0u == _525;
    if (_7115)
    {
        rwtex_5_480[uint2((_513 ^ 7u) + _7039, _7042)] = miss_depth;
    }
    if (7u == _513)
    {
        rwtex_5_480[uint2(8u + _7039, _7043 + (7u - _525))] = miss_depth;
        if (7u == _525)
        {
            rwtex_5_480[uint2(_7027, _7042)] = miss_depth;
        }
        if (_7115)
        {
            rwtex_5_480[uint2(_7027, _7043 + 8u)] = miss_depth;
        }
    }
    if (7u == _525)
    {
        rwtex_5_480[uint2((_513 ^ 7u) + _7039, _7043 + 8u)] = miss_depth;
    }
}
