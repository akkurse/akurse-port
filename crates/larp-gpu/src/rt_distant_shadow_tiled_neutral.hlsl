// Neutral all-miss stub for a1b20bc47e3c9597 (compute: CS_RTDistantShadowTrace32_Tiled).
//
// Replaces the 4 TraceRayInline walks (sceneP/sceneQ) when
// LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1 under LARP_SOFT_RT=1 + LARP_SOFT_RT_MISS=1
// (not in OCCLUDED_WALKS). Derived verbatim from
// shaders/replace/a1b20bc47e3c9597.compute.hlsl (portable heap layout: null slot
// 999999, shared heap-view slot 606783). On all-miss:
// - Sites 1-2 (L532-931): _330 = (_239 & 6u) == 6u implies _571 = 1u, so the skip
//   predicate holds iff _571 == 0u; both branches yield _7785 = 1.0f (1065353216u).
// - Sky early-out (L941): depth == 0.0f writes 0.0f.xxxx.
// - Sites 3-4 (L1009-1550): _7785 == 1.0f uniformly -> _7815 == 0 -> never runs;
//   both L988 and L1553 produce the same _14942.._14948 state.
// - Exact non-RT temporal reprojection (L1575-1934) is preserved verbatim because
//   packed sample count (bits 8..11) and transient history depend on live reprojection
//   and reset flags. Static sampler s1 (_56) stays at index 1 in HostShader::static_samplers
//   because soft_rt_miss does not prune or reorder immediate samplers during lowering.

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
    uint _203;
    uint _204;
    uint _205;
    if (firstbitlow(WaveActiveBallot(true).x) == countbits((WaveGetLaneIndex() >= 32u) ? 4294967295u : ((1u << (WaveGetLaneIndex() & 31u)) - 1u)))
    {
        uint _175 = min(asuint(asfloat(_39.Load<uint>((min((((_89 + 64u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u);
        uint _192 = WaveReadLaneFirst(asuint(heap_rwbuf(min(asuint(asfloat(_39.Load<uint>((min((((_119 + 1920u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u))[min((asuint(asfloat(heap_srv_raw(_175).Load<uint>(shifted(_175, (min(((asuint(table_cbv(asuint(asfloat(_39.Load<uint>((min((((_89 + 352u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 0u)).x & 31u) << 3u), 2147483584u) >> 2u) * 4 + 0)))) + (_75 >> 1u)), 134217727u)].xxxx.x));
        _203 = (_192 >> 16u) & 65535u;
        _204 = ((_192 >> 8u) & 255u) << 4u;
        _205 = (_192 & 255u) << 4u;
    }
    else
    {
        _203 = 0u;
        _204 = 0u;
        _205 = 0u;
    }
    uint _211 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
    uint _213 = min(68u, 2147483584u);
    uint _219 = min(72u, 2147483584u);
    uint _225 = min(76u, 2147483584u);
    float _230 = asfloat(heap_srv_raw(_211).Load<uint>(shifted(_211, (_225 >> 2u) * 4 + 0)));
    uint _231 = min(80u, 2147483584u);
    float _236 = asfloat(heap_srv_raw(_211).Load<uint>(shifted(_211, (_231 >> 2u) * 4 + 0)));
    uint _237 = WaveReadLaneFirst(_205);
    uint _238 = WaveReadLaneFirst(_204);
    uint _239 = WaveReadLaneFirst(_203);
    uint _240 = _237 + ((_84 % 8u) << 1u);
    uint _241 = _238 + ((((_84 / 8u) % 4u) << 1u) + ((_75 << 3u) & 8u));
    bool _244 = asfloat(heap_srv_raw(_211).Load<uint>(shifted(_211, (_213 >> 2u) * 4 + 0))) > float(_240);
    bool _245 = asfloat(heap_srv_raw(_211).Load<uint>(shifted(_211, (_219 >> 2u) * 4 + 0))) > float(_241);
    if (!(_244 ? (!_245) : true))
    {
        uint _248 = _241 >> 1u;
        uint _251 = _240 >> 1u;
        uint _252 = _248 << 1u;
        uint _253 = _251 << 1u;
        uint _258 = min((((_119 + 2240u) >> 5u) << 2u), 2147483584u);
        uint _272 = ((_241 >> 3u) + (_240 >> 3u)) + asuint(table_cbv(asuint(asfloat(_39.Load<uint>((_258 >> 2u) * 4 + 0))), 13u)).w;
        uint _273 = 1u + _272;
        uint _274 = 1u & _272;
        uint _276 = _274 | _253;
        uint _278 = ((_273 >> 1u) & 1u) | _252;
        float _281 = 0.5f + float(_276);
        float _283 = 0.5f + float(_278);
        float _284 = _230 * _281;
        uint _285 = asuint(_284);
        float _286 = _236 * _283;
        uint _287 = asuint(_286);
        if (!((0.0f > _284) || ((1.0f <= _284) || ((0.0f > _286) || (1.0f <= _286)))))
        {
            uint _301 = min((((_119 + 320u) >> 5u) << 2u), 2147483584u);
            uint _307 = min(asuint(asfloat(_39.Load<uint>((_301 >> 2u) * 4 + 0))), 999999u);
            uint _313 = min((((_89 + 224u) >> 5u) << 2u), 2147483584u);
            uint _319 = min(asuint(asfloat(_39.Load<uint>((_313 >> 2u) * 4 + 0))), 999999u);
            uint _323 = 1u | _253;
            uint _324 = 1u | _252;
            uint _329 = (_273 & 2u) | _274;
            bool _330 = (_239 & 6u) == 6u;
            uint _331 = min(1520u, 2147483584u);
            float4 _338 = heap_tex2d(_319).Load(int3(uint2(_253, _252), 0u));
            float _341 = _338.x;
            uint _342 = asuint(_341);
            float4 _343 = heap_tex2d(_319).Load(int3(uint2(_323, _252), 0u));
            float _345 = _343.x;
            uint _346 = asuint(_345);
            float4 _347 = heap_tex2d(_319).Load(int3(uint2(_253, _324), 0u));
            float _349 = _347.x;
            uint _350 = asuint(_349);
            float4 _351 = heap_tex2d(_319).Load(int3(uint2(_323, _324), 0u));
            float _353 = _351.x;
            uint _354 = asuint(_353);
            bool _357 = 1u == (1u & (asuint(asfloat(heap_srv_raw(_307).Load<uint>(shifted(_307, (_331 >> 2u) * 4 + 0)))) ^ (_248 ^ _251)));
            uint _360 = (_244 && (_245 && _357)) ? 4286578687u : 2139095039u;
            uint _366 = (_244 && (_245 && (0.0f == _341))) ? _360 : _342;
            uint _370 = (_244 && (_245 && (0.0f == _345))) ? _360 : _346;
            float _371 = asfloat(_370);
            float _372 = asfloat(_366);
            bool _373 = _371 > _372;
            bool _378 = _357 ? (!_373) : true;
            bool _380 = _357 ? false : (_371 < _372);
            uint _384 = _378 ? (_380 ? _370 : _366) : _370;
            uint _388 = (_244 && (_245 && (0.0f == _349))) ? _360 : _350;
            float _389 = asfloat(_388);
            float _390 = asfloat(_384);
            bool _391 = _389 > _390;
            bool _395 = _357 ? false : (_389 < _390);
            uint _400 = (_357 ? (!_391) : true) ? (_395 ? _388 : _384) : _388;
            uint _404 = (_244 && (_245 && (0.0f == _353))) ? _360 : _354;
            float _405 = asfloat(_404);
            float _406 = asfloat(_400);
            bool _407 = _405 > _406;
            bool _411 = _357 ? false : (_405 < _406);
            uint _412 = _411 ? 3u : ((_357 && _407) ? 3u : (_395 ? 2u : ((_357 && _391) ? 2u : (_380 ? 1u : (_378 ? 0u : ((_357 && _373) ? 1u : _273))))));
            uint _472;
            uint _473;
            uint _474;
            uint _475;
            uint _476;
            if (_329 != _412)
            {
                float _421 = 1.0f / abs(asfloat((_357 ? (!_407) : true) ? (_411 ? _404 : _400) : _404));
                float _435 = (-0.0f) - abs(asfloat((_244 && (_245 && (3u == _329))) ? _354 : ((_244 && (_245 && (2u == _329))) ? _350 : ((_244 && (_245 && (1u == _329))) ? _346 : _342))));
                float _437 = _435 * _421;
                float _438 = _437 + 1.0f;
                bool _440 = !(0.02500000037252902984619140625f > abs(_438));
                uint _446 = _440 ? ((_412 & 1u) | _253) : _276;
                uint _448 = _440 ? ((_440 ? (_412 >> 1u) : _278) | _252) : _278;
                float _456 = 0.5f + asfloat(_440 ? asuint(float(_446)) : _287);
                float _460 = 0.5f + asfloat(_440 ? asuint(float(_448)) : _285);
                float _464 = _230 * asfloat(_440 ? asuint(_456) : _287);
                float _468 = _236 * asfloat(_440 ? asuint(_460) : _329);
                _472 = _448;
                _473 = _446;
                _474 = _440 ? asuint(_468) : _287;
                _475 = _440 ? asuint(_464) : _285;
                _476 = _440 ? _412 : _329;
            }
            else
            {
                _472 = _278;
                _473 = _276;
                _474 = _287;
                _475 = _285;
                _476 = _329;
            }
            uint _496 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
            uint _498 = min(8u, 2147483584u);
            uint _503 = min(12u, 2147483584u);
            uint _509 = min(16u, 2147483584u);
            uint _514 = min(20u, 2147483584u);
            uint _520 = min(24u, 2147483584u);
            uint _526 = min(28u, 2147483584u);
            uint _532 = min(32u, 2147483584u);
            uint _537 = min(36u, 2147483584u);
            uint _544 = min(40u, 2147483584u);
            uint _550 = min(44u, 2147483584u);
            uint _556 = min(48u, 2147483584u);
            float _567 = asfloat(_474) * (-2.0f);
            float _569 = _567 + 1.0f;
            uint _571 = (_239 >> 2u) & 1u;
            float4 _575 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_119 + 1664u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_473, _472), 0u));
            uint _584 = min((((_119 + 800u) >> 5u) << 2u), 2147483584u);
            float _623 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_514 >> 2u) * 4 + 0))) * _569;
            float _624 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_532 >> 2u) * 4 + 0))) * _569;
            float _625 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_550 >> 2u) * 4 + 0))) * _569;
            uint _629 = asuint(heap_tex2d(min(asuint(asfloat(_39.Load<uint>((_584 >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_473, _472), 0u)).y);
            float _630 = 255.0f * _575.y;
            float _632 = 255.0f * _575.z;
            float _633 = 255.0f * _575.w;
            uint _638 = (uint(_632) << 8u) | uint(_630);
            float _644 = asfloat(_475) * 2.0f;
            float _646 = _644 + (-1.0f);
            uint _651 = 7u & _629;
            float _653 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_509 >> 2u) * 4 + 0))) * _646;
            float _654 = _653 + _623;
            float _655 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_526 >> 2u) * 4 + 0))) * _646;
            float _656 = _655 + _624;
            float _658 = 0.00024420025874860584735870361328125f * float(4095u & _638);
            float _661 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_544 >> 2u) * 4 + 0))) * _646;
            float _662 = _661 + _625;
            float _663 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_520 >> 2u) * 4 + 0))) + _654;
            float _664 = 0.00024420025874860584735870361328125f * float((((uint(_633) << 16u) | _638) >> 12u) & 4095u);
            float _665 = _658 * 2.0f;
            float _666 = _665 + (-1.0f);
            float _667 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_537 >> 2u) * 4 + 0))) + _656;
            float _668 = _664 * 2.0f;
            float _669 = _668 + (-1.0f);
            float _671 = 1.0f - abs(_666);
            float _673 = _671 - abs(_669);
            float _678 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_503 >> 2u) * 4 + 0))) + 1.0f;
            float _679 = (-0.0f) - _673;
            float _686 = clamp(((asuint(_679) & 2147483647u) == 0u) ? _679 : max(_679, _679), 0.0f, 1.0f);
            float _687 = asfloat((_244 && (_245 && (3u == _476))) ? _354 : ((_244 && (_245 && (2u == _476))) ? _350 : ((_244 && (_245 && (1u == _476))) ? _346 : _342)));
            float _688 = _678 - _687;
            float _691 = (-0.0f) - _686;
            float _694 = 1.0f / _688;
            float _695 = _669 + ((_244 && (_245 && (0.0f <= _669))) ? _691 : _686);
            uint _699 = 3u & _629;
            float _700 = _695 * _695;
            float _701 = _666 + ((_244 && (_245 && (0.0f <= _666))) ? _691 : _686);
            float _704 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_498 >> 2u) * 4 + 0))) * _694;
            float _705 = _701 * _701;
            float _706 = _705 + _700;
            float _708 = _673 * _673;
            float _709 = _708 + _706;
            float _711 = rsqrt(_709);
            float _716 = (-0.0f) - _704;
            float _717 = (_244 && (_245 && ((2u == _651) || ((1u == _699) || (1u == (1u & (_629 >> 6u))))))) ? _716 : _704;
            uint _718 = asuint(_717);
            float _719 = asfloat(heap_srv_raw(_496).Load<uint>(shifted(_496, (_556 >> 2u) * 4 + 0))) + _662;
            float _720 = abs(_717);
            float _721 = _663 * _720;
            float _722 = _721 + 0.0f;
            float _723 = _667 * _720;
            float _724 = _723 + 0.0f;
            float _725 = _719 * _720;
            float _726 = _725 + 0.0f;
            float _727 = _701 * _711;
            uint _728 = asuint(_727);
            float _729 = _695 * _711;
            uint _730 = asuint(_729);
            float _732 = _673 * _711;
            uint _733 = asuint(_732);
            uint _7785 = 1065353216u;
            uint _7786 = (0u == _571) ? 1u : 0u;
                uint _7790 = min((((_89 + 320u) >> 5u) << 2u), 2147483584u);
                bool _7791 = 0.0f == _687;
                uint _7803;
                uint _7804;
                uint _7805;
                uint _7806;
                if (_7791)
                {
                    heap_rwtex2d(min(asuint(asfloat(_39.Load<uint>((_7790 >> 2u) * 4 + 0))), 999999u))[uint2(_251, _248)] = 0.0f.xxxx;
                    _7803 = 0u;
                    _7804 = 0u;
                    _7805 = 0u;
                    _7806 = 0u;
                }
                else
                {
                    _7803 = _253;
                    _7804 = _252;
                    _7805 = _472;
                    _7806 = _473;
                }
            if (!_7791)
            {
                    uint _7840;
                    if (countbits(WaveActiveBallot(_244 && (_245 && (0u != _7786))).x) != 0u)
                    {
                        _7840 = 4294967295u;
                    }
                    else
                    {
                        _7840 = (asuint(table_cbv(asuint(asfloat(_39.Load<uint>((_258 >> 2u) * 4 + 0))), 13u)).y != 0u) ? 4294967295u : 0u;
                    }
                    bool _7852 = 4294967295u == _7840;
                    uint _7855 = uint(_244 && (_245 && _7852));
                uint _14942 = _7805;
                uint _14943 = _7806;
                uint _14944 = _474;
                uint _14945 = _475;
                uint _14946 = _718;
                uint _14947 = _7785;
                uint _14948 = _7855;
                        uint _14949 = WaveReadLaneFirst(_14948);
                        bool _14950 = _14949 != 0u;
                        uint _15871;
                        uint _15872;
                        if (_14950)
                        {
                            _15871 = _14947;
                            _15872 = (_244 && (_245 && _14950)) ? 0u : 1065353216u;
                        }
                        else
                        {
                            uint _14959 = min(asuint(asfloat(_39.Load<uint>((_313 >> 2u) * 4 + 0))), 999999u);
                            uint _14962 = 1u | _14943;
                            uint _14975 = 1u | _14942;
                            float _14977 = mad(asfloat(_14944), -2.0f, 1.0f);
                            float _14979 = mad(asfloat(_14945), 2.0f, -1.0f);
                            float4 _14982 = heap_tex2d(_14959).Load(int3(uint2(_7803, _7804), 0u));
                            float _14984 = _14982.x;
                            uint _14985 = asuint(_14984);
                            float4 _14986 = heap_tex2d(_14959).Load(int3(uint2(_14962, _7804), 0u));
                            float _14988 = _14986.x;
                            uint _14989 = asuint(_14988);
                            float4 _14990 = heap_tex2d(_14959).Load(int3(uint2(_7803, _14975), 0u));
                            float _14992 = _14990.x;
                            uint _14993 = asuint(_14992);
                            float4 _14994 = heap_tex2d(_14959).Load(int3(uint2(_14962, _14975), 0u));
                            float _14996 = _14994.x;
                            uint _14997 = asuint(_14996);
                            uint _15003 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
                            float _15008 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_526 >> 2u) * 4 + 0)));
                            float _15012 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_532 >> 2u) * 4 + 0)));
                            float _15016 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_537 >> 2u) * 4 + 0)));
                            float _15020 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_544 >> 2u) * 4 + 0)));
                            float _15024 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_509 >> 2u) * 4 + 0)));
                            float _15028 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_514 >> 2u) * 4 + 0)));
                            float _15032 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_520 >> 2u) * 4 + 0)));
                            float _15036 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_550 >> 2u) * 4 + 0)));
                            float _15040 = asfloat(heap_srv_raw(_15003).Load<uint>(shifted(_15003, (_556 >> 2u) * 4 + 0)));
                            uint4 _15055 = asuint(table_cbv(asuint(asfloat(_39.Load<uint>((min((((_89 + 448u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 16u));
                            uint _15063 = min(asuint(asfloat(_39.Load<uint>((_301 >> 2u) * 4 + 0))), 999999u);
                            float _15073 = mad(_15008, _14979, mad(_15012, _14977, _15016));
                            float _15076 = _15073 * _729;
                            float _15083 = asfloat(_15055.x);
                            float _15084 = asfloat(_15055.y) - _15083;
                            float _15087 = 1.0f / _15084;
                            float _15091 = abs(asfloat(_14946)) - _15083;
                            float _15093 = 1.0f - abs(mad(mad(_15020, _14979, mad(_15036, _14977, _15040)), _732, mad(mad(_15024, _14979, mad(_15028, _14977, _15032)), _727, ((_15073 == 0.0f) || (_729 == 0.0f)) ? 0.0f : _15076)));
                            bool _15094 = 1u == (1u & (asuint(asfloat(heap_srv_raw(_15063).Load<uint>(shifted(_15063, (_331 >> 2u) * 4 + 0)))) ^ ((_14942 ^ _14943) >> 1u)));
                            float _15095 = _15093 * _15093;
                            float _15097 = (_15093 == 0.0f) ? 0.0f : _15095;
                            float _15098 = _15091 * _15087;
                            uint _15106 = (_244 && (_245 && _15094)) ? 4286578687u : 2139095039u;
                            float _15117 = 4.0f * mad(5.0f, _15097, 1.0f);
                            uint _15119 = uint(int(mad(12.0f, clamp(((_15091 == 0.0f) || (_15087 == 0.0f)) ? 0.0f : _15098, 0.0f, 1.0f), 4.0f)));
                            bool _15121 = _244 && (_245 && (3u == (7u & asuint(heap_tex2d(min(asuint(asfloat(_39.Load<uint>((_584 >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_14943, _14942), 0u)).y))));
                            uint _15124 = _15121 ? 1024416809u : asuint(mad(_15097, 0.00999999977648258209228515625f, 0.02500000037252902984619140625f));
                            float _15126 = float(int(_15119));
                            uint _15131 = (_244 && (_245 && (0.0f == _14984))) ? _15106 : _14985;
                            uint _15135 = (_244 && (_245 && (0.0f == _14988))) ? _15106 : _14989;
                            float _15136 = asfloat(_15135);
                            float _15137 = asfloat(_15131);
                            bool _15138 = _15136 > _15137;
                            bool _15143 = _15094 ? (!_15138) : true;
                            bool _15145 = _15094 ? false : (_15136 < _15137);
                            uint _15148 = _15143 ? (_15145 ? _15135 : _15131) : _15135;
                            uint _15152 = (_244 && (_245 && (0.0f == _14992))) ? _15106 : _14993;
                            float _15153 = asfloat(_15152);
                            float _15154 = asfloat(_15148);
                            bool _15155 = _15153 > _15154;
                            bool _15159 = _15094 ? false : (_15153 < _15154);
                            uint _15164 = (_15094 ? (!_15155) : true) ? (_15159 ? _15152 : _15148) : _15152;
                            uint _15168 = (_244 && (_245 && (0.0f == _14996))) ? _15106 : _14997;
                            float _15169 = asfloat(_15168);
                            float _15170 = asfloat(_15164);
                            bool _15171 = _15169 > _15170;
                            bool _15175 = _15094 ? false : (_15169 < _15170);
                            uint _15176 = _15175 ? 3u : ((_15094 && _15171) ? 3u : (_15159 ? 2u : ((_15094 && _15155) ? 2u : (_15145 ? 1u : (_15143 ? 0u : ((_15094 && _15138) ? 1u : _15119))))));
                            uint _15211;
                            uint _15212;
                            uint _15213;
                            if (0u != _15176)
                            {
                                float _15184 = 1.0f / abs(asfloat((_15094 ? (!_15171) : true) ? (_15175 ? _15168 : _15164) : _15168));
                                float _15186 = (-0.0f) - abs(_14984);
                                float _15187 = mad(_15186, _15184, 1.0f);
                                bool _15191 = abs(_15187) >= asfloat(_15124);
                                _15211 = _15191 ? ((_15176 & 1u) | _7803) : _7803;
                                _15212 = _15191 ? ((_15191 ? (_15176 >> 1u) : _15124) | _7804) : _7804;
                                _15213 = _15191 ? ((_244 && (_245 && (_15191 && (3u == _15176)))) ? _14997 : (_15191 ? ((_244 && (_245 && (_15191 && (2u == _15176)))) ? _14993 : _14989) : asuint(_15187))) : _14985;
                            }
                            else
                            {
                                _15211 = _7803;
                                _15212 = _7804;
                                _15213 = _14985;
                            }
                            uint _15232 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
                            float _15237 = asfloat(heap_srv_raw(_15232).Load<uint>(shifted(_15232, (_213 >> 2u) * 4 + 0)));
                            float _15241 = asfloat(heap_srv_raw(_15232).Load<uint>(shifted(_15232, (_219 >> 2u) * 4 + 0)));
                            float _15245 = asfloat(heap_srv_raw(_15232).Load<uint>(shifted(_15232, (_225 >> 2u) * 4 + 0)));
                            float _15249 = asfloat(heap_srv_raw(_15232).Load<uint>(shifted(_15232, (_231 >> 2u) * 4 + 0)));
                            float _15252 = 0.5f + float(_15211);
                            float _15253 = 0.5f + float(_15212);
                            float4 _15254 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_89 + 288u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_15211, _15212), 0u));
                            float _15258 = _15254.y + _15253;
                            float _15259 = _15254.x + _15252;
                            float _15260 = _15249 * _15258;
                            bool _15261 = _15249 == 0.0f;
                            float _15264 = (_15261 || (_15258 == 0.0f)) ? 0.0f : _15260;
                            float _15265 = _15245 * _15259;
                            bool _15266 = _15245 == 0.0f;
                            float _15269 = (_15266 || (_15259 == 0.0f)) ? 0.0f : _15265;
                            float _15271 = mad(_15269, 2.0f, -1.0f);
                            bool _15273 = abs(mad(_15264, 2.0f, -1.0f)) < 1.0f;
                            bool _15275 = abs(_15271) < 1.0f;
                            uint _16698;
                            uint _16700;
                            if (_15273 ? (!_15275) : true)
                            {
                                _16698 = _14947;
                                _16700 = 1065353216u;
                            }
                            else
                            {
                                uint _15287 = min(asuint(asfloat(_39.Load<uint>((min(((_89 >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u);
                                uint _15328 = asuint(heap_tex2d(min(asuint(asfloat(_39.Load<uint>((_584 >> 2u) * 4 + 0))), 999999u)).Load(int3(uint2(_15211, _15212), 0u)).y);
                                float _15329 = _15241 * 0.5f;
                                float _15331 = (_15241 == 0.0f) ? 0.0f : _15329;
                                float _15334 = 1.0f + floor(mad(_15237, _15269, -0.5f));
                                float _15335 = 1.0f + floor(mad(_15241, _15264, -0.5f));
                                float _15336 = mad(_15331, _15264, -0.25f);
                                float _15338 = 1.0f / _15331;
                                float _15339 = _15237 * 0.5f;
                                float _15341 = (_15237 == 0.0f) ? 0.0f : _15339;
                                float _15342 = _15245 * _15334;
                                float _15346 = _15249 * _15335;
                                float _15351 = _15253 + _15253;
                                float _15352 = mad(_15341, _15269, -0.25f);
                                float _15353 = 1.0f / _15341;
                                float4 _15357 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_89 + 256u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).GatherRed(_56, float2((_15266 || (_15334 == 0.0f)) ? 0.0f : _15342, (_15261 || (_15335 == 0.0f)) ? 0.0f : _15346));
                                float _15362 = 1.0f + floor(_15336);
                                float _15363 = (-0.0f) - _15351;
                                float _15364 = mad(_15363, _15249, 1.0f);
                                float _15366 = _15252 + _15252;
                                uint _15372 = min(asuint(asfloat(_39.Load<uint>((_97 >> 2u) * 4 + 0))), 999999u);
                                float _15378 = asfloat(heap_srv_raw(_15372).Load<uint>(shifted(_15372, (min(4u, 2147483584u) >> 2u) * 4 + 0)));
                                float _15382 = asfloat(heap_srv_raw(_15372).Load<uint>(shifted(_15372, (_498 >> 2u) * 4 + 0)));
                                uint _15392 = asuint(asfloat(_39.Load<uint>((_258 >> 2u) * 4 + 0)));
                                uint4 _15396 = asuint(table_cbv(_15392, 0u));
                                uint4 _15402 = asuint(table_cbv(_15392, 1u));
                                uint4 _15408 = asuint(table_cbv(_15392, 2u));
                                uint4 _15414 = asuint(table_cbv(_15392, 3u));
                                float _15418 = frac(_15336);
                                float _15420 = (_15418 >= 1.0f) ? 0.999999940395355224609375f : _15418;
                                float _15422 = 1.0f + floor(_15352);
                                float _15423 = 1.0f - mad(_15249, _15258, _15264);
                                float _15424 = _15362 * _15338;
                                float _15429 = mad(_15366, _15245, -1.0f);
                                float _15430 = frac(_15352);
                                float _15432 = (_15430 >= 1.0f) ? 0.999999940395355224609375f : _15430;
                                float _15433 = _15422 * _15353;
                                float _15438 = 1.0f - _15420;
                                float _15441 = 1.0f - _15432;
                                float4 _15444 = heap_tex2d(min(asuint(asfloat(_39.Load<uint>((min((((_89 + 192u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 999999u)).GatherRed(_56, float2(((_15422 == 0.0f) || (_15353 == 0.0f)) ? 0.0f : _15433, ((_15362 == 0.0f) || (_15338 == 0.0f)) ? 0.0f : _15424));
                                uint _15446 = asuint(_15444.x);
                                uint _15448 = asuint(_15444.y);
                                uint _15450 = asuint(_15444.z);
                                uint _15452 = asuint(_15444.w);
                                float _15453 = _15438 * _15432;
                                bool _15454 = _15438 == 0.0f;
                                bool _15455 = _15432 == 0.0f;
                                float _15457 = (_15454 || _15455) ? 0.0f : _15453;
                                float _15469 = asfloat(heap_srv_raw(_15287).Load<uint>(shifted(_15287, (min(276u, 2147483584u) >> 2u) * 4 + 0)));
                                float _15475 = asfloat(heap_srv_raw(_15287).Load<uint>(shifted(_15287, (min(280u, 2147483584u) >> 2u) * 4 + 0)));
                                float _15476 = mad(_15008, _15429, mad(_15012, _15364, _15016));
                                float _15477 = _15438 * _15441;
                                bool _15478 = _15441 == 0.0f;
                                float _15480 = (_15454 || _15478) ? 0.0f : _15477;
                                float _15481 = mad(_15024, _15429, mad(_15028, _15364, _15032));
                                float _15482 = asfloat(heap_srv_raw(_15372).Load<uint>(shifted(_15372, (_503 >> 2u) * 4 + 0))) + 1.0f;
                                float _15493 = _15482 - asfloat(_15213);
                                float _15495 = mad(asfloat(_15402.x), _15271, mad(asfloat(_15402.y), _15423, asfloat(_15402.z)));
                                float _15497 = mad(asfloat(_15396.x), _15271, mad(asfloat(_15396.y), _15423, asfloat(_15396.z)));
                                float _15499 = mad(asfloat(_15408.x), _15271, mad(asfloat(_15408.y), _15423, asfloat(_15408.z)));
                                float _15500 = _15420 * _15432;
                                bool _15501 = _15420 == 0.0f;
                                float _15503 = (_15501 || _15455) ? 0.0f : _15500;
                                float _15504 = 1.0f / _15493;
                                float _15506 = _15441 * _15420;
                                float _15508 = (_15478 || _15501) ? 0.0f : _15506;
                                float _15509 = 1.0f / _15241;
                                float _15510 = mad(_15020, _15429, mad(_15036, _15364, _15040));
                                float _15511 = _15382 * _15504;
                                float _15515 = ((_15382 == 0.0f) || (_15504 == 0.0f)) ? 0.0f : _15511;
                                float _15529 = (-0.0f) - _15515;
                                float _15530 = (_244 && (_245 && (_15273 && (_15275 && ((1u == (3u & _15328)) || ((2u == (7u & _15328)) || (1u == (1u & (_15328 >> 6u))))))))) ? _15529 : _15515;
                                float _15531 = abs(_15357.w);
                                float _15532 = _15497 * _15531;
                                bool _15533 = _15497 == 0.0f;
                                bool _15534 = _15531 == 0.0f;
                                float _15537 = _15499 * _15531;
                                bool _15538 = _15499 == 0.0f;
                                float _15541 = _15495 * _15531;
                                bool _15542 = _15495 == 0.0f;
                                float _15545 = abs(_15357.z);
                                float _15546 = _15495 * _15545;
                                bool _15547 = _15545 == 0.0f;
                                float _15550 = abs(_15357.x);
                                float _15551 = _15495 * _15550;
                                bool _15552 = _15550 == 0.0f;
                                float _15555 = _15499 * _15545;
                                float _15558 = abs(_15357.y);
                                float _15559 = _15495 * _15558;
                                bool _15560 = _15558 == 0.0f;
                                float _15563 = _15497 * _15545;
                                float _15566 = abs(_15530);
                                float _15567 = (-0.0f) - ((_15542 || _15547) ? 0.0f : _15546);
                                float _15569 = _15499 * _15558;
                                float _15572 = (-0.0f) - ((_15538 || _15547) ? 0.0f : _15555);
                                float _15574 = _15497 * _15550;
                                float _15577 = _15497 * _15558;
                                float _15580 = _15499 * _15550;
                                float _15583 = (-0.0f) - ((_15542 || _15560) ? 0.0f : _15559);
                                float _15585 = (-0.0f) - ((_15542 || _15534) ? 0.0f : _15541);
                                float _15587 = (-0.0f) - ((_15542 || _15552) ? 0.0f : _15551);
                                float _15589 = (-0.0f) - ((_15533 || _15547) ? 0.0f : _15563);
                                float _15591 = asfloat(_15414.y);
                                float _15592 = _15591 + mad(_15476, _15566, _15567);
                                float _15593 = (-0.0f) - ((_15533 || _15560) ? 0.0f : _15577);
                                float _15595 = _15591 + mad(_15476, _15566, _15583);
                                float _15596 = (-0.0f) - ((_15538 || _15560) ? 0.0f : _15569);
                                float _15598 = (-0.0f) - ((_15538 || _15534) ? 0.0f : _15537);
                                float _15600 = asfloat(_15414.x);
                                float _15601 = _15600 + mad(_15481, _15566, _15589);
                                float _15602 = _15469 * _15592;
                                bool _15603 = _15469 == 0.0f;
                                bool _15604 = _15592 == 0.0f;
                                float _15607 = _15592 * _15592;
                                float _15609 = _15600 + mad(_15481, _15566, _15593);
                                float _15610 = (-0.0f) - ((_15538 || _15552) ? 0.0f : _15580);
                                float _15612 = _15469 * _15595;
                                bool _15613 = _15595 == 0.0f;
                                float _15616 = _15595 * _15595;
                                float _15618 = (-0.0f) - ((_15533 || _15552) ? 0.0f : _15574);
                                float _15620 = _15591 + mad(_15476, _15566, _15585);
                                float _15621 = (-0.0f) - ((_15533 || _15534) ? 0.0f : _15532);
                                float _15623 = _15591 + mad(_15476, _15566, _15587);
                                float _15624 = (-0.0f) - asfloat(heap_srv_raw(_15287).Load<uint>(shifted(_15287, (min(272u, 2147483584u) >> 2u) * 4 + 0)));
                                float _15625 = (-0.0f) - ((_15603 || _15604) ? 0.0f : _15602);
                                float _15627 = asfloat(_15414.z);
                                float _15628 = _15627 + mad(_15510, _15566, _15572);
                                float _15630 = _15627 + mad(_15510, _15566, _15596);
                                float _15631 = (-0.0f) - ((_15603 || _15613) ? 0.0f : _15612);
                                float _15634 = _15600 + mad(_15481, _15566, _15621);
                                float _15635 = _15469 * _15620;
                                bool _15636 = _15620 == 0.0f;
                                float _15639 = _15620 * _15620;
                                float _15641 = _15469 * _15623;
                                bool _15642 = _15623 == 0.0f;
                                float _15645 = _15600 + mad(_15481, _15566, _15618);
                                float _15646 = _15623 * _15623;
                                float _15648 = (-0.0f) - _15628;
                                float _15649 = mad(_15648, _15475, mad(_15601, _15624, _15625));
                                float _15651 = (-0.0f) - _15630;
                                float _15652 = mad(_15651, _15475, mad(_15609, _15624, _15631));
                                float _15655 = _15627 + mad(_15510, _15566, _15598);
                                float _15656 = (-0.0f) - ((_15603 || _15636) ? 0.0f : _15635);
                                float _15659 = _15627 + mad(_15510, _15566, _15610);
                                float _15660 = (-0.0f) - ((_15603 || _15642) ? 0.0f : _15641);
                                float _15663 = _15566 * _15378;
                                float _15667 = ((_15566 == 0.0f) || (_15378 == 0.0f)) ? 0.0f : _15663;
                                float _15668 = (-0.0f) - _15649;
                                float _15670 = (-0.0f) - _15652;
                                float _15679 = (-0.0f) - _15655;
                                float _15680 = mad(_15679, _15475, mad(_15634, _15624, _15656));
                                float _15682 = (-0.0f) - _15659;
                                float _15683 = mad(_15682, _15475, mad(_15645, _15624, _15660));
                                float _15686 = _15667 * _15509;
                                float _15690 = ((_15667 == 0.0f) || (_15509 == 0.0f)) ? 0.0f : _15686;
                                float _15693 = asfloat(_15121 ? 1109393408u : asuint(_15117)) * asfloat((_244 && (_245 && (_15273 && (_15275 && (0.0f > _15530))))) ? 1073741824u : 1094713344u);
                                float _15694 = (-0.0f) - _15680;
                                float _15696 = (-0.0f) - _15683;
                                uint _15700 = (_15450 >> 8u) & 15u;
                                float _15701 = _15693 * _15690;
                                float _15705 = ((_15693 == 0.0f) || (_15690 == 0.0f)) ? 0.0f : _15701;
                                uint _15707 = (_15448 >> 8u) & 15u;
                                uint _15709 = (_15452 >> 8u) & 15u;
                                uint _15714 = (_15446 >> 8u) & 15u;
                                float _15746 = asfloat((_244 && (_245 && (_15273 && (_15275 && ((0u != _15700) && (sqrt(mad(_15668, _15649, mad(_15628, _15628, mad(_15601, _15601, _15604 ? 0.0f : _15607)))) < _15705)))))) ? 1065353216u : 0u);
                                float _15747 = _15457 * _15746;
                                float _15751 = ((_15457 == 0.0f) || (_15746 == 0.0f)) ? 0.0f : _15747;
                                float _15752 = asfloat((_244 && (_245 && (_15273 && (_15275 && ((0u != _15707) && (sqrt(mad(_15670, _15652, mad(_15630, _15630, mad(_15609, _15609, _15613 ? 0.0f : _15616)))) < _15705)))))) ? 1065353216u : 0u);
                                float _15753 = _15503 * _15752;
                                float _15757 = ((_15503 == 0.0f) || (_15752 == 0.0f)) ? 0.0f : _15753;
                                float _15758 = asfloat((_244 && (_245 && (_15273 && (_15275 && ((0u != _15714) && (sqrt(mad(_15696, _15683, mad(_15659, _15659, mad(_15645, _15645, _15642 ? 0.0f : _15646)))) < _15705)))))) ? 1065353216u : 0u);
                                float _15759 = _15508 * _15758;
                                float _15763 = ((_15508 == 0.0f) || (_15758 == 0.0f)) ? 0.0f : _15759;
                                float _15764 = asfloat((_244 && (_245 && (_15273 && (_15275 && ((0u != _15709) && (sqrt(mad(_15694, _15680, mad(_15655, _15655, mad(_15634, _15634, _15636 ? 0.0f : _15639)))) < _15705)))))) ? 1065353216u : 0u);
                                float _15767 = _15480 * _15764;
                                float _15771 = ((_15480 == 0.0f) || (_15764 == 0.0f)) ? 0.0f : _15767;
                                float _15772 = mad(_15480, _15764, _15751) + mad(_15508, _15758, _15757);
                                uint _16697;
                                uint _16699;
                                if (9.9999997473787516355514526367188e-05f < _15772)
                                {
                                    float _15774 = 1.0f / _15772;
                                    float _15776 = float(_15700 & 255u);
                                    float _15780 = float(_15450 & 255u);
                                    float _15782 = float(_15452 & 255u);
                                    float _15785 = 0.0039215688593685626983642578125f * _15780;
                                    float _15788 = (_15780 == 0.0f) ? 0.0f : _15785;
                                    float _15789 = _15774 * _15751;
                                    bool _15790 = _15774 == 0.0f;
                                    float _15793 = (_15790 || (_15751 == 0.0f)) ? 0.0f : _15789;
                                    float _15794 = _15774 * _15771;
                                    float _15797 = (_15790 || (_15771 == 0.0f)) ? 0.0f : _15794;
                                    float _15798 = _15774 * _15757;
                                    float _15801 = (_15790 || (_15757 == 0.0f)) ? 0.0f : _15798;
                                    float _15802 = _15774 * _15763;
                                    float _15805 = (_15790 || (_15763 == 0.0f)) ? 0.0f : _15802;
                                    float _15806 = _15788 * _15788;
                                    float _15808 = (_15788 == 0.0f) ? 0.0f : _15806;
                                    float _15809 = _15776 * _15793;
                                    bool _15811 = _15793 == 0.0f;
                                    float _15817 = float(_15448 & 255u);
                                    float _15818 = 0.0039215688593685626983642578125f * _15782;
                                    float _15820 = (_15782 == 0.0f) ? 0.0f : _15818;
                                    float _15822 = 0.0039215688593685626983642578125f * _15817;
                                    float _15824 = (_15817 == 0.0f) ? 0.0f : _15822;
                                    float _15826 = _15824 * _15824;
                                    float _15831 = float(_15446 & 255u);
                                    float _15832 = _15820 * _15820;
                                    float _15835 = _15808 * _15793;
                                    float _15839 = 1.0f + mad(float(_15714 & 255u), _15805, mad(float(_15707 & 255u), _15801, mad(float(_15709 & 255u), _15797, ((_15776 == 0.0f) || _15811) ? 0.0f : _15809)));
                                    float _15841 = 0.0039215688593685626983642578125f * _15831;
                                    float _15843 = (_15831 == 0.0f) ? 0.0f : _15841;
                                    uint _15846 = asuint(_15839) | asuint(_15126);
                                    float _15850 = ((_15846 & 2147483647u) == 0u) ? asfloat(_15846) : min(_15839, _15126);
                                    uint _15851 = asuint(_15850);
                                    float _15852 = _15843 * _15843;
                                    float _15863 = mad((_15843 == 0.0f) ? 0.0f : _15852, _15805, mad((_15824 == 0.0f) ? 0.0f : _15826, _15801, mad((_15820 == 0.0f) ? 0.0f : _15832, _15797, ((_15808 == 0.0f) || _15811) ? 0.0f : _15835)));
                                    float _15864 = 1.0f / ((((1065353216u | _15851) & 2147483647u) == 0u) ? asfloat(1065353216u & _15851) : max(1.0f, _15850));
                                    float _15866 = asfloat(_14947) - _15863;
                                    _16697 = asuint(mad(_15864, _15866, _15863));
                                    _16699 = _15851;
                                }
                                else
                                {
                                    _16697 = _14947;
                                    _16699 = 1065353216u;
                                }
                                _16698 = _16697;
                                _16700 = _16699;
                            }
                            _15871 = _16698;
                            _15872 = _16700;
                        }
                        float _15876 = 0.5f + asfloat(_15872);
                        uint _15877 = uint(_15876);
                        heap_rwtex2d(min(asuint(asfloat(_39.Load<uint>((_7790 >> 2u) * 4 + 0))), 999999u))[uint2(_251, _248)] = asfloat((((15u < _15877) ? 15u : _15877) << 8u) | uint(mad(255.0f, sqrt(asfloat(_15871)), 0.5f))).xxxx;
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
