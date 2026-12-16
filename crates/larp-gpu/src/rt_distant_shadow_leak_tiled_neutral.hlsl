// Neutral all-miss stub for e8c962358d862e3f (compute: CS_RTDistantShadowTraceLeakPlug32_Tiled).
//
// Replaces the 5 TraceRayInline walks (scene_c/scene_p/scene_q) when
// LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1 under LARP_SOFT_RT=1 + LARP_SOFT_RT_MISS=1
// (not in OCCLUDED_WALKS). Derived verbatim from
// shaders/replace/e8c962358d862e3f.compute.hlsl (portable heap layout: null slot
// 999999, shared heap-view slot 606783). On all-miss:
// - Site 1 (L541-675): let _941 = (_241 >> 13u) & 1u. If _941 == 0u, L541 skips and
//   sets _3838 = 0u. If _941 == 1u, both L541 skip and L551 trace (root-load 0 or miss)
//   yield _3836 = 1.0f, _3837 = 0u (leak bit 8192u stays 0), _3838 = 1u.
// - Sites 2-3 (L690-1103): _332 = (_241 & 6u) == 6u implies _569 = 1u, so L690 skips
//   iff _569 == 0u; both branches yield _10626 = 1.0f, _10627 = 0u, _10628 = _3838.
// - Sky early-out (L1113): depth == 0.0f writes 0.0f.xxxx.
// - Sites 4-5 (L1181-1724): _10626 == 1.0f uniformly -> _10663 == 0 -> never runs;
//   both L1160 and L1727 produce the same _17795.._17801 state.
// - Exact non-RT temporal reprojection (L1749-2110) is preserved verbatim.

ByteAddressBuffer _39 : register(t252, space1);
static const uint HEAP_VIEW_SLOT = 606783u;
float4 table_cbv(uint e, uint row)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, 999999u)];
    return asfloat(b.Load4((placed ? (e << 4u) : 0u) + (row << 4u)));
}
RWBuffer<float4> heap_rwbuf(uint i) { RWBuffer<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> heap_rwtex2d(uint i) { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer view_shifts : register(t253, space1);
uint shifted(uint slot, uint off) { uint s = view_shifts.Load<uint>(min(slot, 2097151u) * 4); uint b = off + s; return b < s ? off : b; }
ByteAddressBuffer heap_srv_raw(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> heap_tex2d(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

cbuffer _50_52 : register(b0, space0)
{
    float4 _52_m0[2] : packoffset(c0);
};

SamplerState _56 : register(s1, space0);

static uint3 gl_WorkGroupID;
static uint gl_LocalInvocationIndex;
struct SPIRV_Cross_Input
{
    uint3 gl_WorkGroupID : SV_GroupID;
    uint gl_LocalInvocationIndex : SV_GroupIndex;
};

void comp_main()
{
    uint4 _73 = asuint(_52_m0[1u]);
    uint _75 = gl_WorkGroupID.x + _73.w;
    uint _78 = WaveReadLaneFirst(gl_LocalInvocationIndex);
    uint _84 = (_78 & 4294967264u) + WaveGetLaneIndex();
    uint _89 = _73.y;
    uint _97 = min((((_89 + 128u) >> 5u) << 2u), 2147483584u);
    uint _119 = _73.x;
    uint _205;
    uint _206;
    uint _207;
    if (firstbitlow(WaveActiveBallot(true).x) == countbits((WaveGetLaneIndex() >= 32u) ? 4294967295u : ((1u << (WaveGetLaneIndex() & 31u)) - 1u)))
    {
        uint _177 = min(asuint(asfloat(_39.Load<uint>((min((((_89 + 64u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u);
        uint _194 = WaveReadLaneFirst(asuint(heap_rwbuf(min(asuint(asfloat(_39.Load<uint>((min((((_119 + 1920u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u))[min((asuint(asfloat(heap_srv_raw(_177).Load<uint>(shifted(_177, (min(((asuint(table_cbv(asuint(asfloat(_39.Load<uint>((min((((_89 + 352u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 0u)).x & 31u) << 3u), 2147483584u) >> 2u) * 4 + 0)))) + (_75 >> 1u)), 134217727u)].x));
        _205 = (_194 >> 16u) & 65535u;
        _206 = ((_194 >> 8u) & 255u) << 4u;
        _207 = (_194 & 255u) << 4u;
    }
    else
    {
        _205 = 0u;
        _206 = 0u;
        _207 = 0u;
    }
    uint _213 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
    uint _215 = min(68u, 2147483584u);
    uint _221 = min(72u, 2147483584u);
    uint _227 = min(76u, 2147483584u);
    float _232 = asfloat(heap_srv_raw(_213).Load<uint>(shifted(_213, (_227 >> 2u) * 4 + 0)));
    uint _233 = min(80u, 2147483584u);
    float _238 = asfloat(heap_srv_raw(_213).Load<uint>(shifted(_213, (_233 >> 2u) * 4 + 0)));
    uint _239 = WaveReadLaneFirst(_207);
    uint _240 = WaveReadLaneFirst(_206);
    uint _241 = WaveReadLaneFirst(_205);
    uint _242 = _239 + ((_84 % 8u) << 1u);
    uint _243 = _240 + ((((_84 / 8u) % 4u) << 1u) + ((_75 << 3u) & 8u));
    bool _246 = asfloat(heap_srv_raw(_213).Load<uint>(shifted(_213, (_215 >> 2u) * 4 + 0))) > float(_242);
    bool _247 = asfloat(heap_srv_raw(_213).Load<uint>(shifted(_213, (_221 >> 2u) * 4 + 0))) > float(_243);
    if (!(_246 ? (!_247) : true))
    {
        uint _250 = _243 >> 1u;
        uint _253 = _242 >> 1u;
        uint _254 = _250 << 1u;
        uint _255 = _253 << 1u;
        uint _260 = min((((_119 + 2240u) >> 5u) << 2u), 2147483584u);
        uint _274 = ((_243 >> 3u) + (_242 >> 3u)) + asuint(table_cbv(asuint(asfloat(_39.Load<uint>((_260 >> 2u) * 4 + 0))), 13u)).w;
        uint _275 = 1u + _274;
        uint _276 = 1u & _274;
        uint _278 = _276 | _255;
        uint _280 = ((_275 >> 1u) & 1u) | _254;
        float _283 = 0.5f + float(_278);
        float _285 = 0.5f + float(_280);
        float _286 = _232 * _283;
        uint _287 = asuint(_286);
        float _288 = _238 * _285;
        uint _289 = asuint(_288);
        if (!((0.0f > _286) || ((1.0f <= _286) || ((0.0f > _288) || (1.0f <= _288)))))
        {
            uint _303 = min((((_119 + 320u) >> 5u) << 2u), 2147483584u);
            uint _309 = min(asuint(asfloat(_39.Load<uint>((_303 >> 2u) * 4 + 0))), 999999u);
            uint _315 = min((((_89 + 224u) >> 5u) << 2u), 2147483584u);
            uint _321 = min(asuint(asfloat(_39.Load<uint>((_315 >> 2u) * 4 + 0))), 999999u);
            uint _325 = 1u | _255;
            uint _326 = 1u | _254;
            uint _331 = (_275 & 2u) | _276;
            bool _332 = (_241 & 6u) == 6u;
            uint _333 = min(1520u, 2147483584u);
            float4 _340 = heap_tex2d(_321).Load(int3(uint2(_255, _254), 0u));
            float _343 = _340.x;
            uint _344 = asuint(_343);
            float4 _345 = heap_tex2d(_321).Load(int3(uint2(_325, _254), 0u));
            float _347 = _345.x;
            uint _348 = asuint(_347);
            float4 _349 = heap_tex2d(_321).Load(int3(uint2(_255, _326), 0u));
            float _351 = _349.x;
            uint _352 = asuint(_351);
            float4 _353 = heap_tex2d(_321).Load(int3(uint2(_325, _326), 0u));
            float _355 = _353.x;
            uint _356 = asuint(_355);
            bool _359 = 1u == (1u & (asuint(asfloat(heap_srv_raw(_309).Load<uint>(shifted(_309, (_333 >> 2u) * 4 + 0)))) ^ (_250 ^ _253)));
            uint _362 = (_246 && (_247 && _359)) ? 4286578687u : 2139095039u;
            uint _368 = (_246 && (_247 && (0.0f == _343))) ? _362 : _344;
            uint _372 = (_246 && (_247 && (0.0f == _347))) ? _362 : _348;
            float _373 = asfloat(_372);
            float _374 = asfloat(_368);
            bool _375 = _373 > _374;
            bool _380 = _359 ? (!_375) : true;
            bool _382 = _359 ? false : (_373 < _374);
            uint _386 = _380 ? (_382 ? _372 : _368) : _372;
            uint _390 = (_246 && (_247 && (0.0f == _351))) ? _362 : _352;
            float _391 = asfloat(_390);
            float _392 = asfloat(_386);
            bool _393 = _391 > _392;
            bool _397 = _359 ? false : (_391 < _392);
            uint _402 = (_359 ? (!_393) : true) ? (_397 ? _390 : _386) : _390;
            uint _406 = (_246 && (_247 && (0.0f == _355))) ? _362 : _356;
            float _407 = asfloat(_406);
            float _408 = asfloat(_402);
            bool _409 = _407 > _408;
            bool _413 = _359 ? false : (_407 < _408);
            uint _414 = _413 ? 3u : ((_359 && _409) ? 3u : (_397 ? 2u : ((_359 && _393) ? 2u : (_382 ? 1u : (_380 ? 0u : ((_359 && _375) ? 1u : _275))))));
            uint _474;
            uint _475;
            uint _476;
            uint _477;
            uint _478;
            if (_331 != _414)
            {
                float _423 = 1.0f / abs(asfloat((_359 ? (!_409) : true) ? (_413 ? _406 : _402) : _406));
                float _437 = (-0.0f) - abs(asfloat((_246 && (_247 && (3u == _331))) ? _356 : ((_246 && (_247 && (2u == _331))) ? _352 : ((_246 && (_247 && (1u == _331))) ? _348 : _344))));
                float _439 = _437 * _423;
                float _440 = _439 + 1.0f;
                bool _442 = !(0.02500000037252902984619140625f > abs(_440));
                uint _448 = _442 ? ((_414 & 1u) | _255) : _278;
                uint _450 = _442 ? ((_442 ? (_414 >> 1u) : _280) | _254) : _280;
                float _458 = 0.5f + asfloat(_442 ? asuint(float(_448)) : _289);
                float _462 = 0.5f + asfloat(_442 ? asuint(float(_450)) : _287);
                float _466 = _232 * asfloat(_442 ? asuint(_458) : _289);
                float _470 = _238 * asfloat(_442 ? asuint(_462) : _331);
                _474 = _448;
                _475 = _450;
                _476 = _442 ? asuint(_470) : _289;
                _477 = _442 ? asuint(_466) : _287;
                _478 = _442 ? _414 : _331;
            }
            else
            {
                _474 = _278;
                _475 = _280;
                _476 = _289;
                _477 = _287;
                _478 = _331;
            }
            uint _498 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
            uint _500 = min(8u, 2147483584u);
            uint _505 = min(12u, 2147483584u);
            uint _511 = min(16u, 2147483584u);
            uint _516 = min(20u, 2147483584u);
            uint _522 = min(24u, 2147483584u);
            uint _528 = min(28u, 2147483584u);
            uint _534 = min(32u, 2147483584u);
            uint _539 = min(36u, 2147483584u);
            uint _545 = min(40u, 2147483584u);
            uint _551 = min(44u, 2147483584u);
            uint _557 = min(48u, 2147483584u);
            uint _569 = (_241 >> 2u) & 1u;
            float4 _573 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_119 + 1664u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_474, _475), 0u));
            uint _582 = min((((_119 + 800u) >> 5u) << 2u), 2147483584u);
            uint _624 = asuint(heap_tex2d(min(asuint(asfloat(_39.Load<uint>((_582 >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_474, _475), 0u)).y);
            float _633 = 255.0f * _573.y;
            float _635 = 255.0f * _573.z;
            float _636 = 255.0f * _573.w;
            uint _641 = (uint(_635) << 8u) | uint(_633);
            float _647 = asfloat(_476) * (-2.0f);
            float _649 = _647 + 1.0f;
            float _654 = asfloat(_477) * 2.0f;
            float _656 = _654 + (-1.0f);
            float _658 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_516 >> 2u) * 4 + 0))) * _649;
            float _659 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_534 >> 2u) * 4 + 0))) * _649;
            float _661 = 0.00024420025874860584735870361328125f * float(4095u & _641);
            float _663 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_551 >> 2u) * 4 + 0))) * _649;
            float _664 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_511 >> 2u) * 4 + 0))) * _656;
            float _665 = _664 + _658;
            float _666 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_528 >> 2u) * 4 + 0))) * _656;
            float _667 = _666 + _659;
            float _668 = 0.00024420025874860584735870361328125f * float((((uint(_636) << 16u) | _641) >> 12u) & 4095u);
            float _669 = _661 * 2.0f;
            float _670 = _669 + (-1.0f);
            float _674 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_545 >> 2u) * 4 + 0))) * _656;
            float _675 = _674 + _663;
            float _676 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_522 >> 2u) * 4 + 0))) + _665;
            float _677 = _668 * 2.0f;
            float _678 = _677 + (-1.0f);
            float _680 = 1.0f - abs(_670);
            float _681 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_505 >> 2u) * 4 + 0))) + 1.0f;
            float _682 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_539 >> 2u) * 4 + 0))) + _667;
            uint _683 = 3u & _624;
            float _686 = _680 - abs(_678);
            float _687 = asfloat((_246 && (_247 && (3u == _478))) ? _356 : ((_246 && (_247 && (2u == _478))) ? _352 : ((_246 && (_247 && (1u == _478))) ? _348 : _344)));
            float _688 = _681 - _687;
            float _689 = (-0.0f) - _686;
            float _696 = clamp(((asuint(_689) & 2147483647u) == 0u) ? _689 : max(_689, _689), 0.0f, 1.0f);
            float _697 = 1.0f / _688;
            float _700 = (-0.0f) - _696;
            float _703 = _678 + ((_246 && (_247 && (0.0f <= _678))) ? _700 : _696);
            float _709 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_500 >> 2u) * 4 + 0))) * _697;
            float _710 = asfloat(heap_srv_raw(_498).Load<uint>(shifted(_498, (_557 >> 2u) * 4 + 0))) + _675;
            float _711 = _670 + ((_246 && (_247 && (0.0f <= _670))) ? _700 : _696);
            float _712 = _703 * _703;
            uint _713 = 7u & _624;
            float _719 = _711 * _711;
            float _720 = _719 + _712;
            float _723 = _686 * _686;
            float _724 = _723 + _720;
            float _726 = rsqrt(_724);
            float _731 = (-0.0f) - _709;
            float _732 = (_246 && (_247 && ((1u == _683) || ((2u == _713) || (1u == (1u & (_624 >> 6u))))))) ? _731 : _709;
            uint _733 = asuint(_732);
            float _734 = abs(_732);
            float _735 = _682 * _734;
            float _736 = _735 + 0.0f;
            float _737 = _710 * _734;
            float _738 = _737 + 0.0f;
            float _740 = _676 * _734;
            float _741 = _740 + 0.0f;
            float _742 = _711 * _726;
            uint _743 = asuint(_742);
            float _744 = _703 * _726;
            uint _745 = asuint(_744);
            float _746 = _686 * _726;
            uint _747 = asuint(_746);
            uint _3837 = 0u;
            uint _3838 = (_241 >> 13u) & 1u;
            uint _10626 = 1065353216u;
            uint _10627 = 0u;
            uint _10628 = _3838;
            bool _10630 = 0u != _569;
                    uint _10637 = min((((_89 + 320u) >> 5u) << 2u), 2147483584u);
                    bool _10638 = 0.0f == _687;
                    uint _10650;
                    uint _10651;
                    uint _10652;
                    uint _10653;
                    if (_10638)
                    {
                        heap_rwtex2d(min(asuint(asfloat(_39.Load<uint>((_10637 >> 2u) * 4 + 0))), 999999u))[uint2(_253, _250)] = 0.0f.xxxx;
                        _10650 = 0u;
                        _10651 = 0u;
                        _10652 = 0u;
                        _10653 = 0u;
                    }
                    else
                    {
                        _10650 = _255;
                        _10651 = _254;
                        _10652 = _474;
                        _10653 = _475;
                    }
            if (!_10638)
            {
                        uint _10688;
                        if (countbits(WaveActiveBallot(_246 && (_247 && (0u != ((!_10630) ? (1u ^ _10628) : _10627)))).x) != 0u)
                        {
                            _10688 = 4294967295u;
                        }
                        else
                        {
                            _10688 = (asuint(table_cbv(asuint(asfloat(_39.Load<uint>((_260 >> 2u) * 4 + 0))), 13u)).y != 0u) ? 4294967295u : 0u;
                        }
                        bool _10700 = 4294967295u == _10688;
                        uint _10703 = uint(_246 && (_247 && _10700));
                uint _17795 = _10652;
                uint _17796 = _10653;
                uint _17797 = _476;
                uint _17798 = _477;
                uint _17799 = _733;
                uint _17800 = _10626;
                uint _17801 = _10703;
                            uint _17802 = WaveReadLaneFirst(_17801);
                            bool _17803 = _17802 != 0u;
                            uint _18732;
                            uint _18733;
                            if (_17803)
                            {
                                _18732 = _17800;
                                _18733 = (_246 && (_247 && _17803)) ? 0u : 1065353216u;
                            }
                            else
                            {
                                uint _17812 = min(asuint(asfloat(_39.Load<uint>((_315 >> 2u) * 4 + 0))), 999999u);
                                uint _17815 = 1u | _17795;
                                uint _17828 = 1u | _17796;
                                uint _17834 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
                                float _17839 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_528 >> 2u) * 4 + 0)));
                                float _17843 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_534 >> 2u) * 4 + 0)));
                                float _17847 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_539 >> 2u) * 4 + 0)));
                                float _17851 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_545 >> 2u) * 4 + 0)));
                                float _17855 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_511 >> 2u) * 4 + 0)));
                                float _17859 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_516 >> 2u) * 4 + 0)));
                                float _17863 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_522 >> 2u) * 4 + 0)));
                                uint _17869 = min(asuint(asfloat(_39.Load<uint>((_303 >> 2u) * 4 + 0))), 999999u);
                                float _17877 = mad(asfloat(_17797), -2.0f, 1.0f);
                                float _17879 = mad(asfloat(_17798), 2.0f, -1.0f);
                                uint4 _17894 = asuint(table_cbv(asuint(asfloat(_39.Load<uint>((min((((_89 + 448u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 16u));
                                float4 _17897 = heap_tex2d(_17812).Load(int3(uint2(_10650, _10651), 0u));
                                float _17899 = _17897.x;
                                uint _17900 = asuint(_17899);
                                float4 _17901 = heap_tex2d(_17812).Load(int3(uint2(_17815, _10651), 0u));
                                float _17903 = _17901.x;
                                uint _17904 = asuint(_17903);
                                float4 _17905 = heap_tex2d(_17812).Load(int3(uint2(_10650, _17828), 0u));
                                float _17907 = _17905.x;
                                uint _17908 = asuint(_17907);
                                float4 _17909 = heap_tex2d(_17812).Load(int3(uint2(_17815, _17828), 0u));
                                float _17911 = _17909.x;
                                uint _17912 = asuint(_17911);
                                float _17916 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_551 >> 2u) * 4 + 0)));
                                float _17920 = asfloat(heap_srv_raw(_17834).Load<uint>(shifted(_17834, (_557 >> 2u) * 4 + 0)));
                                float _17924 = mad(_17839, _17879, mad(_17843, _17877, _17847));
                                float _17929 = asfloat(_17894.x);
                                float _17930 = asfloat(_17894.y) - _17929;
                                float _17933 = _17924 * _744;
                                float _17938 = 1.0f / _17930;
                                float _17941 = abs(asfloat(_17799)) - _17929;
                                bool _17942 = 1u == (1u & (asuint(asfloat(heap_srv_raw(_17869).Load<uint>(shifted(_17869, (_333 >> 2u) * 4 + 0)))) ^ ((_17796 ^ _17795) >> 1u)));
                                float _17946 = _17941 * _17938;
                                float _17953 = 1.0f - abs(mad(mad(_17851, _17879, mad(_17916, _17877, _17920)), _746, mad(mad(_17855, _17879, mad(_17859, _17877, _17863)), _742, ((_17924 == 0.0f) || (_744 == 0.0f)) ? 0.0f : _17933)));
                                uint _17959 = (_246 && (_247 && _17942)) ? 4286578687u : 2139095039u;
                                float _17960 = _17953 * _17953;
                                float _17962 = (_17953 == 0.0f) ? 0.0f : _17960;
                                float _17966 = float(int(uint(int(mad(12.0f, clamp(((_17941 == 0.0f) || (_17938 == 0.0f)) ? 0.0f : _17946, 0.0f, 1.0f), 4.0f)))));
                                float _17971 = 4.0f * mad(5.0f, _17962, 1.0f);
                                float _17973 = 0.5f * _17966;
                                uint _17976 = asuint((_17966 == 0.0f) ? 0.0f : _17973);
                                bool _17980 = _246 && (_247 && (3u == (7u & asuint(heap_tex2d(min(asuint(asfloat(_39.Load<uint>((_582 >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_17795, _17796), 0u)).y))));
                                uint _17981 = _17980 ? 1024416809u : asuint(mad(_17962, 0.00999999977648258209228515625f, 0.02500000037252902984619140625f));
                                uint _17987 = (_246 && (_247 && _332)) ? _17976 : asuint(_17966);
                                uint _17991 = (_246 && (_247 && (0.0f == _17899))) ? _17959 : _17900;
                                uint _17995 = (_246 && (_247 && (0.0f == _17903))) ? _17959 : _17904;
                                float _17996 = asfloat(_17995);
                                float _17997 = asfloat(_17991);
                                bool _17998 = _17996 > _17997;
                                bool _18003 = _17942 ? (!_17998) : true;
                                bool _18005 = _17942 ? false : (_17996 < _17997);
                                uint _18008 = _18003 ? (_18005 ? _17995 : _17991) : _17995;
                                uint _18012 = (_246 && (_247 && (0.0f == _17907))) ? _17959 : _17908;
                                float _18013 = asfloat(_18012);
                                float _18014 = asfloat(_18008);
                                bool _18015 = _18013 > _18014;
                                bool _18019 = _17942 ? false : (_18013 < _18014);
                                uint _18024 = (_17942 ? (!_18015) : true) ? (_18019 ? _18012 : _18008) : _18012;
                                uint _18028 = (_246 && (_247 && (0.0f == _17911))) ? _17959 : _17912;
                                float _18029 = asfloat(_18028);
                                float _18030 = asfloat(_18024);
                                bool _18031 = _18029 > _18030;
                                bool _18035 = _17942 ? false : (_18029 < _18030);
                                uint _18036 = _18035 ? 3u : ((_17942 && _18031) ? 3u : (_18019 ? 2u : ((_17942 && _18015) ? 2u : (_18005 ? 1u : (_18003 ? 0u : ((_17942 && _17998) ? 1u : _17976))))));
                                uint _18071;
                                uint _18072;
                                uint _18073;
                                if (0u != _18036)
                                {
                                    float _18044 = 1.0f / abs(asfloat((_17942 ? (!_18031) : true) ? (_18035 ? _18028 : _18024) : _18028));
                                    float _18046 = (-0.0f) - abs(_17899);
                                    float _18047 = mad(_18046, _18044, 1.0f);
                                    bool _18051 = abs(_18047) >= asfloat(_17981);
                                    _18071 = _18051 ? ((_18036 & 1u) | _10650) : _10650;
                                    _18072 = _18051 ? ((_18051 ? (_18036 >> 1u) : _17981) | _10651) : _10651;
                                    _18073 = _18051 ? ((_246 && (_247 && (_18051 && (3u == _18036)))) ? _17912 : (_18051 ? ((_246 && (_247 && (_18051 && (2u == _18036)))) ? _17908 : _17904) : asuint(_18047))) : _17900;
                                }
                                else
                                {
                                    _18071 = _10650;
                                    _18072 = _10651;
                                    _18073 = _17900;
                                }
                                uint _18092 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
                                float _18097 = asfloat(heap_srv_raw(_18092).Load<uint>(shifted(_18092, (_215 >> 2u) * 4 + 0)));
                                float _18101 = asfloat(heap_srv_raw(_18092).Load<uint>(shifted(_18092, (_221 >> 2u) * 4 + 0)));
                                float _18105 = asfloat(heap_srv_raw(_18092).Load<uint>(shifted(_18092, (_227 >> 2u) * 4 + 0)));
                                float _18109 = asfloat(heap_srv_raw(_18092).Load<uint>(shifted(_18092, (_233 >> 2u) * 4 + 0)));
                                float _18112 = 0.5f + float(_18071);
                                float _18113 = 0.5f + float(_18072);
                                float4 _18114 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_89 + 288u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_18071, _18072), 0u));
                                float _18118 = _18114.y + _18113;
                                float _18119 = _18114.x + _18112;
                                float _18120 = _18109 * _18118;
                                bool _18121 = _18109 == 0.0f;
                                float _18124 = (_18121 || (_18118 == 0.0f)) ? 0.0f : _18120;
                                float _18125 = _18105 * _18119;
                                bool _18126 = _18105 == 0.0f;
                                float _18129 = (_18126 || (_18119 == 0.0f)) ? 0.0f : _18125;
                                float _18131 = mad(_18129, 2.0f, -1.0f);
                                bool _18133 = abs(mad(_18124, 2.0f, -1.0f)) < 1.0f;
                                bool _18135 = abs(_18131) < 1.0f;
                                uint _19768;
                                uint _19770;
                                if (_18133 ? (!_18135) : true)
                                {
                                    _19768 = _17800;
                                    _19770 = 1065353216u;
                                }
                                else
                                {
                                    uint _18147 = min(asuint(asfloat(_39.Load<uint>((min(((_89 >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u);
                                    uint _18188 = asuint(heap_tex2d(min(asuint(asfloat(_39.Load<uint>((_582 >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_18071, _18072), 0u)).y);
                                    float _18189 = _18101 * 0.5f;
                                    float _18191 = (_18101 == 0.0f) ? 0.0f : _18189;
                                    float _18194 = 1.0f + floor(mad(_18097, _18129, -0.5f));
                                    float _18195 = 1.0f + floor(mad(_18101, _18124, -0.5f));
                                    float _18196 = mad(_18191, _18124, -0.25f);
                                    float _18198 = 1.0f / _18191;
                                    float _18199 = _18097 * 0.5f;
                                    float _18201 = (_18097 == 0.0f) ? 0.0f : _18199;
                                    float _18202 = _18105 * _18194;
                                    float _18206 = _18109 * _18195;
                                    float _18211 = _18113 + _18113;
                                    float _18212 = mad(_18201, _18129, -0.25f);
                                    float _18213 = 1.0f / _18201;
                                    float4 _18217 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_89 + 256u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).GatherRed(_56, float2((_18126 || (_18194 == 0.0f)) ? 0.0f : _18202, (_18121 || (_18195 == 0.0f)) ? 0.0f : _18206));
                                    float _18222 = 1.0f + floor(_18196);
                                    float _18223 = (-0.0f) - _18211;
                                    float _18224 = mad(_18223, _18109, 1.0f);
                                    float _18226 = _18112 + _18112;
                                    uint _18232 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
                                    float _18238 = asfloat(heap_srv_raw(_18232).Load<uint>(shifted(_18232, (min(4u, 2147483584u) >> 2u) * 4 + 0)));
                                    float _18242 = asfloat(heap_srv_raw(_18232).Load<uint>(shifted(_18232, (_500 >> 2u) * 4 + 0)));
                                    uint _18252 = asuint(asfloat(_39.Load<uint>((_260 >> 2u) * 4 + 0)));
                                    uint4 _18256 = asuint(table_cbv(_18252, 0u));
                                    uint4 _18262 = asuint(table_cbv(_18252, 1u));
                                    uint4 _18268 = asuint(table_cbv(_18252, 2u));
                                    uint4 _18274 = asuint(table_cbv(_18252, 3u));
                                    float _18278 = frac(_18196);
                                    float _18280 = (_18278 >= 1.0f) ? 0.999999940395355224609375f : _18278;
                                    float _18282 = 1.0f + floor(_18212);
                                    float _18283 = 1.0f - mad(_18109, _18118, _18124);
                                    float _18284 = _18222 * _18198;
                                    float _18289 = mad(_18226, _18105, -1.0f);
                                    float _18290 = frac(_18212);
                                    float _18292 = (_18290 >= 1.0f) ? 0.999999940395355224609375f : _18290;
                                    float _18293 = _18282 * _18213;
                                    float _18298 = 1.0f - _18280;
                                    float _18301 = 1.0f - _18292;
                                    float4 _18304 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_89 + 192u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).GatherRed(_56, float2(((_18282 == 0.0f) || (_18213 == 0.0f)) ? 0.0f : _18293, ((_18222 == 0.0f) || (_18198 == 0.0f)) ? 0.0f : _18284));
                                    uint _18306 = asuint(_18304.x);
                                    uint _18308 = asuint(_18304.y);
                                    uint _18310 = asuint(_18304.z);
                                    uint _18312 = asuint(_18304.w);
                                    float _18313 = _18298 * _18292;
                                    bool _18314 = _18298 == 0.0f;
                                    bool _18315 = _18292 == 0.0f;
                                    float _18317 = (_18314 || _18315) ? 0.0f : _18313;
                                    float _18329 = asfloat(heap_srv_raw(_18147).Load<uint>(shifted(_18147, (min(276u, 2147483584u) >> 2u) * 4 + 0)));
                                    float _18335 = asfloat(heap_srv_raw(_18147).Load<uint>(shifted(_18147, (min(280u, 2147483584u) >> 2u) * 4 + 0)));
                                    float _18336 = mad(_17839, _18289, mad(_17843, _18224, _17847));
                                    float _18337 = _18298 * _18301;
                                    bool _18338 = _18301 == 0.0f;
                                    float _18340 = (_18314 || _18338) ? 0.0f : _18337;
                                    float _18341 = mad(_17855, _18289, mad(_17859, _18224, _17863));
                                    float _18342 = asfloat(heap_srv_raw(_18232).Load<uint>(shifted(_18232, (_505 >> 2u) * 4 + 0))) + 1.0f;
                                    float _18353 = _18342 - asfloat(_18073);
                                    float _18355 = mad(asfloat(_18262.x), _18131, mad(asfloat(_18262.y), _18283, asfloat(_18262.z)));
                                    float _18357 = mad(asfloat(_18256.x), _18131, mad(asfloat(_18256.y), _18283, asfloat(_18256.z)));
                                    float _18359 = mad(asfloat(_18268.x), _18131, mad(asfloat(_18268.y), _18283, asfloat(_18268.z)));
                                    float _18360 = _18280 * _18292;
                                    bool _18361 = _18280 == 0.0f;
                                    float _18363 = (_18361 || _18315) ? 0.0f : _18360;
                                    float _18364 = 1.0f / _18353;
                                    float _18366 = _18301 * _18280;
                                    float _18368 = (_18338 || _18361) ? 0.0f : _18366;
                                    float _18369 = 1.0f / _18101;
                                    float _18370 = mad(_17851, _18289, mad(_17916, _18224, _17920));
                                    float _18371 = _18242 * _18364;
                                    float _18375 = ((_18242 == 0.0f) || (_18364 == 0.0f)) ? 0.0f : _18371;
                                    float _18389 = (-0.0f) - _18375;
                                    float _18390 = (_246 && (_247 && (_18133 && (_18135 && ((1u == (3u & _18188)) || ((2u == (7u & _18188)) || (1u == (1u & (_18188 >> 6u))))))))) ? _18389 : _18375;
                                    float _18391 = abs(_18217.w);
                                    float _18392 = _18357 * _18391;
                                    bool _18393 = _18357 == 0.0f;
                                    bool _18394 = _18391 == 0.0f;
                                    float _18397 = _18359 * _18391;
                                    bool _18398 = _18359 == 0.0f;
                                    float _18401 = _18355 * _18391;
                                    bool _18402 = _18355 == 0.0f;
                                    float _18405 = abs(_18217.z);
                                    float _18406 = _18355 * _18405;
                                    bool _18407 = _18405 == 0.0f;
                                    float _18410 = abs(_18217.x);
                                    float _18411 = _18355 * _18410;
                                    bool _18412 = _18410 == 0.0f;
                                    float _18415 = _18359 * _18405;
                                    float _18418 = abs(_18217.y);
                                    float _18419 = _18355 * _18418;
                                    bool _18420 = _18418 == 0.0f;
                                    float _18423 = _18357 * _18405;
                                    float _18426 = abs(_18390);
                                    float _18427 = (-0.0f) - ((_18402 || _18407) ? 0.0f : _18406);
                                    float _18429 = _18359 * _18418;
                                    float _18432 = (-0.0f) - ((_18398 || _18407) ? 0.0f : _18415);
                                    float _18434 = _18357 * _18410;
                                    float _18437 = _18357 * _18418;
                                    float _18440 = _18359 * _18410;
                                    float _18443 = (-0.0f) - ((_18402 || _18420) ? 0.0f : _18419);
                                    float _18445 = (-0.0f) - ((_18402 || _18394) ? 0.0f : _18401);
                                    float _18447 = (-0.0f) - ((_18402 || _18412) ? 0.0f : _18411);
                                    float _18449 = (-0.0f) - ((_18393 || _18407) ? 0.0f : _18423);
                                    float _18451 = asfloat(_18274.y);
                                    float _18452 = _18451 + mad(_18336, _18426, _18427);
                                    float _18453 = (-0.0f) - ((_18393 || _18420) ? 0.0f : _18437);
                                    float _18455 = _18451 + mad(_18336, _18426, _18443);
                                    float _18456 = (-0.0f) - ((_18398 || _18420) ? 0.0f : _18429);
                                    float _18458 = (-0.0f) - ((_18398 || _18394) ? 0.0f : _18397);
                                    float _18460 = asfloat(_18274.x);
                                    float _18461 = _18460 + mad(_18341, _18426, _18449);
                                    float _18462 = _18329 * _18452;
                                    bool _18463 = _18329 == 0.0f;
                                    bool _18464 = _18452 == 0.0f;
                                    float _18467 = _18452 * _18452;
                                    float _18469 = _18460 + mad(_18341, _18426, _18453);
                                    float _18470 = (-0.0f) - ((_18398 || _18412) ? 0.0f : _18440);
                                    float _18472 = _18329 * _18455;
                                    bool _18473 = _18455 == 0.0f;
                                    float _18476 = _18455 * _18455;
                                    float _18478 = (-0.0f) - ((_18393 || _18412) ? 0.0f : _18434);
                                    float _18480 = _18451 + mad(_18336, _18426, _18445);
                                    float _18481 = (-0.0f) - ((_18393 || _18394) ? 0.0f : _18392);
                                    float _18483 = _18451 + mad(_18336, _18426, _18447);
                                    float _18484 = (-0.0f) - asfloat(heap_srv_raw(_18147).Load<uint>(shifted(_18147, (min(272u, 2147483584u) >> 2u) * 4 + 0)));
                                    float _18485 = (-0.0f) - ((_18463 || _18464) ? 0.0f : _18462);
                                    float _18487 = asfloat(_18274.z);
                                    float _18488 = _18487 + mad(_18370, _18426, _18432);
                                    float _18490 = _18487 + mad(_18370, _18426, _18456);
                                    float _18491 = (-0.0f) - ((_18463 || _18473) ? 0.0f : _18472);
                                    float _18494 = _18460 + mad(_18341, _18426, _18481);
                                    float _18495 = _18329 * _18480;
                                    bool _18496 = _18480 == 0.0f;
                                    float _18499 = _18480 * _18480;
                                    float _18501 = _18329 * _18483;
                                    bool _18502 = _18483 == 0.0f;
                                    float _18505 = _18460 + mad(_18341, _18426, _18478);
                                    float _18506 = _18483 * _18483;
                                    float _18508 = (-0.0f) - _18488;
                                    float _18509 = mad(_18508, _18335, mad(_18461, _18484, _18485));
                                    float _18511 = (-0.0f) - _18490;
                                    float _18512 = mad(_18511, _18335, mad(_18469, _18484, _18491));
                                    float _18515 = _18487 + mad(_18370, _18426, _18458);
                                    float _18516 = (-0.0f) - ((_18463 || _18496) ? 0.0f : _18495);
                                    float _18519 = _18487 + mad(_18370, _18426, _18470);
                                    float _18520 = (-0.0f) - ((_18463 || _18502) ? 0.0f : _18501);
                                    float _18523 = _18426 * _18238;
                                    float _18527 = ((_18426 == 0.0f) || (_18238 == 0.0f)) ? 0.0f : _18523;
                                    float _18528 = (-0.0f) - _18509;
                                    float _18530 = (-0.0f) - _18512;
                                    float _18539 = (-0.0f) - _18515;
                                    float _18540 = mad(_18539, _18335, mad(_18494, _18484, _18516));
                                    float _18542 = (-0.0f) - _18519;
                                    float _18543 = mad(_18542, _18335, mad(_18505, _18484, _18520));
                                    float _18546 = _18527 * _18369;
                                    float _18550 = ((_18527 == 0.0f) || (_18369 == 0.0f)) ? 0.0f : _18546;
                                    float _18553 = asfloat(_17980 ? 1109393408u : asuint(_17971)) * asfloat((_246 && (_247 && (_18133 && (_18135 && (0.0f > _18390))))) ? 1073741824u : 1094713344u);
                                    float _18554 = (-0.0f) - _18540;
                                    float _18556 = (-0.0f) - _18543;
                                    uint _18560 = (_18310 >> 8u) & 15u;
                                    float _18561 = _18553 * _18550;
                                    float _18565 = ((_18553 == 0.0f) || (_18550 == 0.0f)) ? 0.0f : _18561;
                                    uint _18567 = (_18308 >> 8u) & 15u;
                                    uint _18569 = (_18312 >> 8u) & 15u;
                                    uint _18574 = (_18306 >> 8u) & 15u;
                                    float _18606 = asfloat((_246 && (_247 && (_18133 && (_18135 && ((0u != _18560) && (sqrt(mad(_18528, _18509, mad(_18488, _18488, mad(_18461, _18461, _18464 ? 0.0f : _18467)))) < _18565)))))) ? 1065353216u : 0u);
                                    float _18607 = _18317 * _18606;
                                    float _18611 = ((_18317 == 0.0f) || (_18606 == 0.0f)) ? 0.0f : _18607;
                                    float _18612 = asfloat((_246 && (_247 && (_18133 && (_18135 && ((0u != _18567) && (sqrt(mad(_18530, _18512, mad(_18490, _18490, mad(_18469, _18469, _18473 ? 0.0f : _18476)))) < _18565)))))) ? 1065353216u : 0u);
                                    float _18613 = _18363 * _18612;
                                    float _18617 = ((_18363 == 0.0f) || (_18612 == 0.0f)) ? 0.0f : _18613;
                                    float _18618 = asfloat((_246 && (_247 && (_18133 && (_18135 && ((0u != _18574) && (sqrt(mad(_18556, _18543, mad(_18519, _18519, mad(_18505, _18505, _18502 ? 0.0f : _18506)))) < _18565)))))) ? 1065353216u : 0u);
                                    float _18619 = _18368 * _18618;
                                    float _18623 = ((_18368 == 0.0f) || (_18618 == 0.0f)) ? 0.0f : _18619;
                                    float _18624 = asfloat((_246 && (_247 && (_18133 && (_18135 && ((0u != _18569) && (sqrt(mad(_18554, _18540, mad(_18515, _18515, mad(_18494, _18494, _18496 ? 0.0f : _18499)))) < _18565)))))) ? 1065353216u : 0u);
                                    float _18627 = _18340 * _18624;
                                    float _18631 = ((_18340 == 0.0f) || (_18624 == 0.0f)) ? 0.0f : _18627;
                                    float _18632 = mad(_18340, _18624, _18611) + mad(_18368, _18618, _18617);
                                    uint _19767;
                                    uint _19769;
                                    if (9.9999997473787516355514526367188e-05f < _18632)
                                    {
                                        float _18634 = 1.0f / _18632;
                                        float _18636 = float(_18560 & 255u);
                                        float _18640 = float(_18310 & 255u);
                                        float _18642 = float(_18312 & 255u);
                                        float _18645 = 0.0039215688593685626983642578125f * _18640;
                                        float _18648 = (_18640 == 0.0f) ? 0.0f : _18645;
                                        float _18649 = _18634 * _18611;
                                        bool _18650 = _18634 == 0.0f;
                                        float _18653 = (_18650 || (_18611 == 0.0f)) ? 0.0f : _18649;
                                        float _18654 = _18634 * _18631;
                                        float _18657 = (_18650 || (_18631 == 0.0f)) ? 0.0f : _18654;
                                        float _18658 = _18634 * _18617;
                                        float _18661 = (_18650 || (_18617 == 0.0f)) ? 0.0f : _18658;
                                        float _18662 = _18634 * _18623;
                                        float _18665 = (_18650 || (_18623 == 0.0f)) ? 0.0f : _18662;
                                        float _18666 = _18648 * _18648;
                                        float _18668 = (_18648 == 0.0f) ? 0.0f : _18666;
                                        float _18669 = _18636 * _18653;
                                        bool _18671 = _18653 == 0.0f;
                                        float _18677 = float(_18308 & 255u);
                                        float _18678 = 0.0039215688593685626983642578125f * _18642;
                                        float _18680 = (_18642 == 0.0f) ? 0.0f : _18678;
                                        float _18682 = 0.0039215688593685626983642578125f * _18677;
                                        float _18684 = (_18677 == 0.0f) ? 0.0f : _18682;
                                        float _18686 = _18684 * _18684;
                                        float _18691 = float(_18306 & 255u);
                                        float _18692 = _18680 * _18680;
                                        float _18695 = _18668 * _18653;
                                        float _18699 = 1.0f + mad(float(_18574 & 255u), _18665, mad(float(_18567 & 255u), _18661, mad(float(_18569 & 255u), _18657, ((_18636 == 0.0f) || _18671) ? 0.0f : _18669)));
                                        float _18701 = 0.0039215688593685626983642578125f * _18691;
                                        float _18703 = (_18691 == 0.0f) ? 0.0f : _18701;
                                        uint _18707 = asuint(_18699) | _17987;
                                        float _18711 = ((_18707 & 2147483647u) == 0u) ? asfloat(_18707) : min(_18699, asfloat(_17987));
                                        uint _18712 = asuint(_18711);
                                        float _18713 = _18703 * _18703;
                                        float _18724 = mad((_18703 == 0.0f) ? 0.0f : _18713, _18665, mad((_18684 == 0.0f) ? 0.0f : _18686, _18661, mad((_18680 == 0.0f) ? 0.0f : _18692, _18657, ((_18668 == 0.0f) || _18671) ? 0.0f : _18695)));
                                        float _18725 = 1.0f / ((((1065353216u | _18712) & 2147483647u) == 0u) ? asfloat(1065353216u & _18712) : max(1.0f, _18711));
                                        float _18727 = asfloat(_17800) - _18724;
                                        _19767 = asuint(mad(_18725, _18727, _18724));
                                        _19769 = _18712;
                                    }
                                    else
                                    {
                                        _19767 = _17800;
                                        _19769 = 1065353216u;
                                    }
                                    _19768 = _19767;
                                    _19770 = _19769;
                                }
                                _18732 = _19768;
                                _18733 = _19770;
                            }
                            float _18737 = 0.5f + asfloat(_18733);
                            uint _18742 = uint(_18737);
                            heap_rwtex2d(min(asuint(asfloat(_39.Load<uint>((_10637 >> 2u) * 4 + 0))), 999999u))[uint2(_253, _250)] = asfloat(((((15u < _18742) ? 15u : _18742) << 8u) | ((_246 && (_247 && (0u != _3837))) ? 8192u : 0u)) | uint(mad(255.0f, sqrt(asfloat(_18732)), 0.5f))).xxxx;
            }
        }
    }
}

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main(SPIRV_Cross_Input stage_input)
{
    gl_WorkGroupID = stage_input.gl_WorkGroupID;
    gl_LocalInvocationIndex = stage_input.gl_LocalInvocationIndex;
    comp_main();
}
