// Neutral miss stub for 6d7fe7745ab9c6d8 (compute: RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar).
//
// Replaces the 7 TraceRayInline / software-BVH walks when
// LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1 under soft-RT miss mode
// (`LARP_SOFT_RT=1`, `LARP_SOFT_RT_MISS=1`). Not listed in `OCCLUDED_WALKS`
// (`crates/larp-shader/src/emit/by_hash.rs:665`), so independent of
// `LARP_SOFT_RT_SUN_GI`.
//
// Derived verbatim from shaders/replace/6d7fe7745ab9c6d8.compute.hlsl
// (portable heap layout: null slot 999999, shared heap-view slot 606783):
// - Inactive lanes (`!_203`, `_266 == 0xffffffff`, bit 29 set, or bit 31 clear)
//   set both bins to 65535u and perform no writes (L249, L337-346, L11927-11939).
// - For active lanes on all-miss across all 4 paths (site 1, sites 2+5, site 3,
//   sites 4+6, plus all NaN/Inf guards), _24471=31u, _24472=0u,
//   _24475=_24479=0xffffffff, _24476=_24478=_24482=_24483=0u, _24480=0xbf800000
//   (-1.0f), skipping h_rwbuf_171_384 (L10213), h_uav_raw_171_416 (L10683-10684),
//   h_rwbuf_171_384 (L11144), site 7, and h_rwtex2d_171_544 (L11617).
// - `_24973 || _24974` holds (L10239-10288, including the degenerate `_1013==0`
//   cap on sites 2+5 / 4+6 where `_24473=1023u`), yielding `_24994=0xbf800000`,
//   `_28975=cb_204_4128[39].x`, `_28976=65535u`, `_28977=0u`, `_28980=0u`,
//   `_28981=_24484`.
// - Writes:
//   1. h_rwtex2d_171_576[xy].x = -1.0f (preserving .yzw, L11673).
//   2. h_rwbuf_171_512[base+{0,1,2}] = (0xf8003c00u | bit15(_24484),
//      0xfffe03ffu, 0x0ffff800u | cap_bits) (L11702-11704).
//   3. h_rwbuf_171_448[uint(_29043)] = 0.0f (L11708).
//   4. h_rwtex2d_171_608[xy] = miss_bin if miss_bin != 65535u (L11859-11862).
//   5. First bin loop `_29451` is always 65535u (h_uav_raw_171_352 skipped);
//      second bin loop `_29450` is wave-uniform `miss_bin` on active lanes and
//      65535u elsewhere, collapsed to one WaveActiveBallot InterlockedAdd into
//      h_uav_raw_171_480 (L11967-11989).

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
cbuffer _65_67 : register(b0, space0)
{
    float4 _67_m0[5] : packoffset(c0);
};

Buffer<float4> heap_Buffer_float4(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer heap_ByteAddressBuffer(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
RWBuffer<float4> heap_RWBuffer_float4(uint i) { RWBuffer<float4> r = ResourceDescriptorHeap[i]; return r; }
RWByteAddressBuffer heap_RWByteAddressBuffer(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> heap_RWTexture2D_float4(uint i) { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> heap_Texture2D_float4(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

uint read_shift(uint slot)
{
    return view_shifts.Load<uint>((min((min(slot, 2097151u) << 2u), 2147483584u) >> 2u) * 4u);
}

uint shifted_by(uint s, uint off)
{
    uint b = off + s;
    return (b < s) ? off : b;
}

uint4 cbv_load4(ByteAddressBuffer b, uint base, uint byte_off)
{
    return b.Load4((min(base + byte_off, 2147483584u) >> 2u) * 4u);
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
    uint4 _154 = asuint(_67_m0[3u]);
    uint _159 = WaveReadLaneFirst(gl_LocalInvocationIndex);
    uint _165 = ((_159 & 4294967264u) + WaveGetLaneIndex()) % 32u;
    uint4 _170 = asuint(_67_m0[1u]);
    uint _204 = _170.x;
    uint _171 = _170.y;
    uint _191 = _170.z;

    uint tl_171_64 = table_lists.Load<uint>(((_171 + 64u) >> 5u) << 2u);
    uint _197 = asuint(heap_Buffer_float4(min(tl_171_64, 999999u)).Load(min((gl_WorkGroupID.x + _154.x), 134217727u)).x);
    bool _203 = ((_197 >> 27u) + 4294967295u) >= _165;

    uint miss_bin = 65535u;
    if (_203)
    {
        uint tl_171_96 = table_lists.Load<uint>(((_171 + 96u) >> 5u) << 2u);
        uint _239 = asuint(heap_Buffer_float4(min(tl_171_96, 999999u)).Load(min(((_197 & 134217727u) + _165), 134217727u)).x);
        uint _244 = 65535u & _239;
        uint _245 = _239 >> 16u;

        uint tl_171_640 = table_lists.Load<uint>(((_171 + 640u) >> 5u) << 2u);
        uint _266 = asuint(heap_RWTexture2D_float4(min(tl_171_640, 999999u))[uint2(_244, _245)].x);
        uint _527 = _266 >> 30u;
        bool active = (4294967295u != _266) && !((1u == (1u & (_266 >> 29u))) || (0u == (2u & _527)));
        if (active)
        {
            uint tl_204_4128 = table_lists.Load<uint>(((_204 + 4128u) >> 5u) << 2u);
            bool cbp_204_4128 = (tl_204_4128 >> 31u) != 0u;
            uint cbo_204_4128 = cbp_204_4128 ? (tl_204_4128 << 4u) : 0u;
            ByteAddressBuffer cb_204_4128 = heap_ByteAddressBuffer(min((cbp_204_4128 ? 606783u : tl_204_4128), 999999u));

            uint resolution_row = min(_191, 2u);
            uint _315 = cbv_load4(cb_204_4128, cbo_204_4128, resolution_row << 4u).x;
            uint _362 = cbv_load4(cb_204_4128, cbo_204_4128, (3u + resolution_row) << 4u).x;

            uint _522 = _245;
            uint _523 = _244;
            if (asfloat(_315) != asfloat(_362))
            {
                uint4 _385 = cbv_load4(cb_204_4128, cbo_204_4128, _191 << 4u);
                uint4 _418 = cbv_load4(cb_204_4128, cbo_204_4128, (_191 + 3u) << 4u);
                uint4 _461 = cbv_load4(cb_204_4128, cbo_204_4128, (_191 + 32u) << 4u);
                uint _493 = uint(round(asfloat(_385.w) * asfloat(_418.y))) * _245;
                uint _494 = uint(round(asfloat(_385.z) * asfloat(_418.x))) * _244;
                uint _497 = 1013904223u + (_493 * 1664525u);
                uint _501 = 1013904223u + ((_497 + _494) * 1664525u);
                uint _504 = (_501 * 1664525u) + _497;
                uint _506 = (_504 >> 16u) ^ _504;
                uint _509 = ((_501 >> 16u) ^ _501) + (_506 * 1664525u);
                uint _511 = (_509 * 1664525u) + _506;
                _522 = (1u & (((_511 >> 16u) ^ _511) + _461.y)) + _493;
                _523 = (1u & (((_509 >> 16u) ^ _509) + _461.x)) + _494;
            }

            // Reconstruct primary ray origin/direction (L351-474) for exact bit 15
            // (`_24484`: L4421 / L9001) and `_1013 == 0u` cap bits (L4424 / L9004).
            float _600 = (0.00024420025874860584735870361328125f * float(4095u & _266)) * 2.0f + (-1.0f);
            float _603 = (0.00024420025874860584735870361328125f * float((_266 >> 12u) & 4095u)) * 2.0f + (-1.0f);
            float _675 = (1.0f - abs(_600)) - abs(_603);
            float _689 = clamp((-0.0f) - _675, 0.0f, 1.0f);
            float _693 = (-0.0f) - _689;
            float _700 = _600 + ((0.0f <= _600) ? _693 : _689);
            float _701 = _603 + ((0.0f <= _603) ? _693 : _689);
            float _734 = rsqrt((_675 * _675) + ((_700 * _700) + (_701 * _701)));
            float _747 = _700 * _734;
            float _743 = _701 * _734;
            float _746 = _675 * _734;

            uint tl_171_320 = table_lists.Load<uint>(((_171 + 320u) >> 5u) << 2u);
            float _623 = heap_Texture2D_float4(min(tl_171_320, 999999u)).Load(int3(int(_244), int(_245), 0)).x;

            uint tl_171_192 = table_lists.Load<uint>(((_171 + 192u) >> 5u) << 2u);
            uint s_171_192 = min(tl_171_192, 999999u);
            ByteAddressBuffer cam = heap_ByteAddressBuffer(s_171_192);
            uint sh_171_192 = read_shift(s_171_192);

            float _698 = asfloat(cam.Load<uint>(shifted_by(sh_171_192, 80u))) * (0.5f + float(_522));
            float _699 = asfloat(cam.Load<uint>(shifted_by(sh_171_192, 76u))) * (0.5f + float(_523));
            float _705 = (_698 * (-2.0f)) + 1.0f;
            float _707 = (_699 * 2.0f) + (-1.0f);
            float _728 = asfloat(cam.Load<uint>(shifted_by(sh_171_192, 36u))) + ((asfloat(cam.Load<uint>(shifted_by(sh_171_192, 28u))) * _707) + (asfloat(cam.Load<uint>(shifted_by(sh_171_192, 32u))) * _705));
            float _729 = asfloat(cam.Load<uint>(shifted_by(sh_171_192, 24u))) + ((asfloat(cam.Load<uint>(shifted_by(sh_171_192, 16u))) * _707) + (asfloat(cam.Load<uint>(shifted_by(sh_171_192, 20u))) * _705));
            float _730 = asfloat(cam.Load<uint>(shifted_by(sh_171_192, 48u))) + ((asfloat(cam.Load<uint>(shifted_by(sh_171_192, 40u))) * _707) + (asfloat(cam.Load<uint>(shifted_by(sh_171_192, 44u))) * _705));

            float _749 = (-0.0f) - rsqrt((_730 * _730) + ((_729 * _729) + (_728 * _728)));
            float _750 = _728 * _749;
            float _752 = _729 * _749;
            float _754 = _730 * _749;
            float _757 = (-0.0f) - _752;
            float _770 = (-0.0f) - _750;
            float _761 = (-0.0f) - _754;
            float _763 = (_761 * _746) + ((_757 * _747) + ((-0.0f) - (_750 * _743)));
            float _764 = _763 + _763;
            float _767 = (((-0.0f) - _747) * _764) + _757;
            float _772 = (((-0.0f) - _743) * _764) + _770;
            float _776 = (((-0.0f) - _746) * _764) + _761;

            float _778 = 0.0f * _767;
            float _788 = 0.0f * _772;
            float _780 = 0.0f * _776;
            float _782 = _730 * _623;
            float _784 = _729 * _623;
            float _786 = _728 * _623;
            float _798 = (0.0005000000237487256526947021484375f * ((-0.0f) - _782)) + (_780 + _782);
            float _802 = (0.0005000000237487256526947021484375f * ((-0.0f) - _784)) + (_778 + _784);
            float _806 = (0.0005000000237487256526947021484375f * ((-0.0f) - _786)) + (_788 + _786);

            float _908 = 0.0f + _806;
            float _910 = 0.0f + _802;
            float _914 = 0.0f + _798;
            float _990 = sqrt((_798 * _798) + ((_802 * _802) + (_806 * _806)));

            uint tl_204_800 = table_lists.Load<uint>(((_204 + 800u) >> 5u) << 2u);
            uint s_204_800 = min(tl_204_800, 999999u);
            uint sh_204_800 = read_shift(s_204_800);
            float _997 = asfloat(heap_ByteAddressBuffer(s_204_800).Load<uint>(shifted_by(sh_204_800, 1992u)));
            uint _1013 = cbv_load4(cb_204_4128, cbo_204_4128, 26u << 4u).w;

            uint word0_flag = 0u;
            uint word2_flags = 0u;
            bool finite = !is_nonfinite(asuint(_908)) && !is_nonfinite(asuint(_910)) && !is_nonfinite(asuint(_914))
                && !is_nonfinite(asuint(_772)) && !is_nonfinite(asuint(_767)) && !is_nonfinite(asuint(_776));
            if (!(_990 > abs(_997)) && finite)
            {
                float ox = _778 + _910;
                float oy = _788 + _908;
                float oz = _780 + _914;
                float t_exit = 0.0f;
                if (_997 > 0.0f)
                {
                    float r2 = (oz * oz) + ((ox * ox) + (oy * oy));
                    float b = (oz * _776) + ((ox * _767) + (oy * _772));
                    float c = (_997 * ((-0.0f) - _997)) + r2;
                    t_exit = sqrt((b * b) + ((-0.0f) - c)) - b;
                }
                float t_rem = 10000.0f - t_exit;
                bool ran_far = 0.0f < t_rem;
                float final_t = ran_far ? t_rem : 10000.0f;
                if (10000.0f <= final_t)
                {
                    word0_flag = 32768u;
                }
                if (_1013 == 0u)
                {
                    word2_flags = 2147483648u | (ran_far ? 536870912u : 0u);
                }
            }

            // 1. h_rwtex2d_171_576 (L11673): store -1.0f into .x, preserving .yzw.
            uint tl_171_576 = table_lists.Load<uint>(((_171 + 576u) >> 5u) << 2u);
            RWTexture2D<float4> h_rwtex2d_171_576 = heap_RWTexture2D_float4(min(tl_171_576, 999999u));
            h_rwtex2d_171_576[uint2(_244, _245)] = float4(asfloat(3212836864u), h_rwtex2d_171_576[uint2(_244, _245)].yzw);

            // 2. h_rwbuf_171_512 (L11702-11704): miss V-buffer sentinel words.
            float _29043 = mad(asfloat(_315), float(_245), float(_244));
            uint _29048 = uint((_29043 == 0.0f) ? 0.0f : (3.0f * _29043));
            uint tl_171_512 = table_lists.Load<uint>(((_171 + 512u) >> 5u) << 2u);
            RWBuffer<float4> h_rwbuf_171_512 = heap_RWBuffer_float4(min(tl_171_512, 999999u));
            h_rwbuf_171_512[min(_29048, 134217727u)] = asfloat(4160764928u | word0_flag).xxxx;
            h_rwbuf_171_512[min((1u + _29048), 134217727u)] = asfloat(4294837247u).xxxx;
            h_rwbuf_171_512[min((2u + _29048), 134217727u)] = asfloat(268433408u | word2_flags).xxxx;

            // 3. h_rwbuf_171_448 (L11708): `_24472 == 0u`.
            uint tl_171_448 = table_lists.Load<uint>(((_171 + 448u) >> 5u) << 2u);
            RWBuffer<float4> h_rwbuf_171_448 = heap_RWBuffer_float4(min(tl_171_448, 999999u));
            h_rwbuf_171_448[min(uint(_29043), 134217727u)] = 0.0f.xxxx;

            // 4. h_rwtex2d_171_608 (L11859-11862): miss/sky shader bin id.
            miss_bin = cbv_load4(cb_204_4128, cbo_204_4128, 39u << 4u).x;
            if (65535u != miss_bin)
            {
                uint tl_171_608 = table_lists.Load<uint>(((_171 + 608u) >> 5u) << 2u);
                RWTexture2D<float4> h_rwtex2d_171_608 = heap_RWTexture2D_float4(min(tl_171_608, 999999u));
                h_rwtex2d_171_608[uint2(_244, _245)] = asfloat(miss_bin).xxxx;
            }
        }
    }

    // 5. h_uav_raw_171_480 (L11967-11989): wave-uniform miss bin counter.
    //    (First bin `_29451` is unconditionally 65535u, so h_uav_raw_171_352 is untouched.)
    uint matching_lanes = WaveActiveBallot(miss_bin != 65535u).x;
    if ((matching_lanes != 0u) && (firstbitlow(matching_lanes) == WaveGetLaneIndex()))
    {
        uint tl_171_480 = table_lists.Load<uint>(((_171 + 480u) >> 5u) << 2u);
        uint s_171_480 = min(tl_171_480, 999999u);
        RWByteAddressBuffer h_uav_raw_171_480 = heap_RWByteAddressBuffer(s_171_480);
        uint sh_171_480 = read_shift(s_171_480);
        uint prev_count;
        h_uav_raw_171_480.InterlockedAdd(shifted_by(sh_171_480, (min((miss_bin * 4u), 2147483584u) >> 2u) * 4u), countbits(matching_lanes), prev_count);
    }
}
