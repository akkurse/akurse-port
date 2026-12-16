// Neutral miss stub for f22a76fcb967ee59
// (compute: ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar).
//
// Replaces the 5 TraceRayInline walks when LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1
// under soft-RT miss mode (`LARP_SOFT_RT=1`, `LARP_SOFT_RT_MISS=1`). Not in
// `OCCLUDED_WALKS` (`crates/larp-shader/src/emit/by_hash.rs:665`); no
// `LARP_SOFT_RT_SUN_GI` override.
//
// Derived verbatim from shaders/replace/f22a76fcb967ee59.compute.hlsl (portable
// heap layout: null slot 999999, shared heap-view slot 606783):
//   - Wave header `T5 + 0x40` (`_103`, L228-235) gates ray list load `T5 + 0x0`
//     (L237-247). Lanes with `_137 == 0xffffffffu` set `_3652 = 65535u` and skip
//     all writes.
//   - For `_137 != 0xffffffffu`, loads probe `(_195, _196)` from `T5 + 0xe0`
//     (stride 12, L252-261) and packed ray `_203` from `T4 + 0xe0` (L262-264).
//     If `!(0.0f <= _196) || _203 > 1073741823u` (L281-299), writes V-buffer
//     sentinel `0xf8003c00u, 0xfffe03ffu, 0x0ffff800u` to `T5 + 0x160`, `0u` to
//     `T5 + 0x180`, and sets `_3652 = 65535u` (skips `T5 + 0x140` / `T5 + 0x100`).
//   - Otherwise, on the normal miss path (`_cap > 0u`, title sets `0xffff` per
//     L17/L606; `1 <= cascade_count <= 4096`):
//       - All 5 walks miss (`_1941 == 0u`), skipping `T5 + 0x120` (L3283) and
//         `T4 + 0xec0` (L3526-3615).
//       - Miss shader bin `_1972` is loaded from `T5 + 0x1c0` byte `0x4c` (L2516;
//         wave-uniform constant, portable heap `606783u` when bit 31 is set).
//       - Writes `T5 + 0x160[3*_175 + 0..2]` = `0xf8003c00u | (bit15)`, `0xfffe03ffu`,
//         `0x0ffff800u` (L4006-4008), where `bit15` (`_3506`, L2522) is 0 whenever
//         `(_195 & (4u << 26u)) == 0u` and otherwise equals the exact inside-sphere
//         finite `_1710 = uint(10000.0f <= _1708)` (L2178).
//       - Writes `T5 + 0x180[_175] = 0.0f.xxxx` (L4011).
//       - If `_1972 != 65535u`, writes `T5 + 0x140[_175] = asfloat(_1972).xxxx`
//         (L4023) and executes one wave-aggregated `InterlockedAdd` on
//         `T5 + 0x100` at `_1972 * 4u` (+ `shift_T5_100`) with the wave's active
//         lane count (L4025-4068; since `_1972` is wave-uniform, all active lanes
//         share one bin).
//   - Slow fallback (`need_full`) also preserves the exact `_cap == 0u` branch
//     (L2181 -> L2875-3758: `T5 + 0x120` / `T4 + 0xec0` and capped V-buffer words)
//     and the `cascade_count == 0u || cascade_count > 4096u` 4096-iteration guard
//     (L464-518 -> L3971) from `f22a76fcb967ee59.compute.hlsl`.

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
cbuffer _42_44 : register(b0, space0)
{
    float4 _44_m0[4] : packoffset(c0);
};

Buffer<float4> heap_Buffer_float4(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer heap_ByteAddressBuffer(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
RWBuffer<float4> heap_RWBuffer_float4(uint i) { RWBuffer<float4> r = ResourceDescriptorHeap[i]; return r; }
RWByteAddressBuffer heap_RWByteAddressBuffer(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }

bool is_finite_bits(uint b)
{
    return (b & 2139095040u) != 2139095040u;
}

uint f32_to_f16_rne_abs(uint bits)
{
    uint a = bits & 2147483647u;
    uint m = a - 939524096u;
    uint norm = ((m + 4095u) + ((m >> 13u) & 1u)) >> 13u;
    uint e = a >> 23u;
    uint sh_raw = 126u - e;
    uint sh = (sh_raw > 31u) ? 31u : sh_raw;
    uint sig = (e == 0u) ? 0u : ((a & 8388607u) | 8388608u);
    uint sub = sig >> sh;
    uint rbit = sh - 1u;
    uint h = (a > 2139095040u) ? (((a >> 13u) & 1023u) | 32256u)
        : ((a < 947912704u) ? (sub + (((sig >> rbit) & 1u) & (uint((sig & ((1u << rbit) - 1u)) != 0u) | (sub & 1u))))
        : ((a == 2139095040u) ? 31744u
        : ((norm >= 31744u) ? 31744u : norm)));
    return h & 32767u;
}

float load_shifted_clamped_f32(ByteAddressBuffer buf, uint shift, uint off)
{
    uint sum = off + shift;
    return asfloat(buf.Load<uint>((min(((sum < shift) ? off : sum), 2147483584u) >> 2u) * 4u));
}

bool find_cascade(
    ByteAddressBuffer raw_T4_380,
    uint shift_T4_380,
    uint base_off,
    uint zscale_off,
    uint count_off,
    float px,
    float py,
    float pz,
    bool strict_lt,
    out uint out_idx,
    out float out_cx,
    out float out_cy,
    out float out_cz)
{
    float sxy0 = asfloat(raw_T4_380.Load<uint>((base_off + 12u) + shift_T4_380));
    float sz0 = asfloat(raw_T4_380.Load<uint>(zscale_off + shift_T4_380));
    float cx = mad(sxy0, px, asfloat(raw_T4_380.Load<uint>(base_off + shift_T4_380)));
    float cy = mad(sxy0, py, asfloat(raw_T4_380.Load<uint>((base_off + 4u) + shift_T4_380)));
    float cz = mad(sz0, pz, asfloat(raw_T4_380.Load<uint>((base_off + 8u) + shift_T4_380)));
    uint idx = 0u;
    uint iter = 0u;
    for (;;)
    {
        bool inside = strict_lt
            ? ((abs(cx) >= 1.0f) ? false : ((abs(cy) >= 1.0f) ? false : (!(abs(cz) >= 1.0f))))
            : ((abs(cx) > 1.0f) ? false : ((abs(cy) > 1.0f) ? false : (!(abs(cz) > 1.0f))));
        bool step = inside ? false : ((raw_T4_380.Load<uint>(count_off + shift_T4_380) + 4294967295u) > idx);
        if (!step)
        {
            out_idx = idx;
            out_cx = cx;
            out_cy = cy;
            out_cz = cz;
            return true;
        }
        uint next_idx = idx + 1u;
        uint next_iter = iter + 1u;
        if (!(next_iter < 4096u))
        {
            out_idx = idx;
            out_cx = cx;
            out_cy = cy;
            out_cz = cz;
            return false;
        }
        uint stride = next_idx << 4u;
        uint bo = stride + base_off;
        uint zo = stride + zscale_off;
        float sxy = load_shifted_clamped_f32(raw_T4_380, shift_T4_380, bo + 12u);
        float sz = load_shifted_clamped_f32(raw_T4_380, shift_T4_380, zo);
        cx = mad(sxy, px, load_shifted_clamped_f32(raw_T4_380, shift_T4_380, bo));
        cy = mad(sxy, py, load_shifted_clamped_f32(raw_T4_380, shift_T4_380, bo + 4u));
        cz = mad(sz, pz, load_shifted_clamped_f32(raw_T4_380, shift_T4_380, bo + 8u));
        idx = next_idx;
        iter = next_iter;
    }
}

float corner_weight(uint cx, uint cy, uint cz, float gx, float gy, float gz, float dx, float dy, float dz)
{
    float dyf = (0.5f - gy) + float(int(cy));
    float dxf = (0.5f - gx) + float(int(cx));
    float dzf = (0.5f - gz) + float(int(cz));
    bool dy0 = dyf == 0.0f;
    float inv_len = rsqrt(mad(dzf, dzf, mad(dxf, dxf, dy0 ? 0.0f : (dyf * dyf))));
    bool il0 = inv_len == 0.0f;
    float ny = (il0 || dy0) ? 0.0f : (inv_len * dyf);
    float nx = (il0 || (dxf == 0.0f)) ? 0.0f : (inv_len * dxf);
    float nz = (il0 || (dzf == 0.0f)) ? 0.0f : (inv_len * dzf);
    float neg_y = (-0.0f) - dy;
    float neg_x = (-0.0f) - dx;
    float neg_z = (-0.0f) - dz;
    return clamp(mad(nz, neg_z, mad(neg_x, nx, ((neg_y == 0.0f) || (ny == 0.0f)) ? 0.0f : (neg_y * ny))), 0.0f, 1.0f);
}

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main(uint3 gl_WorkGroupID : SV_GroupID)
{
    uint4 _61 = asuint(_44_m0[2u]);
    uint _73 = WaveGetLaneIndex();
    uint4 _78 = asuint(_44_m0[1u]);
    uint _79 = _78.y;
    uint _110 = _78.x;

    uint slot_T5_40 = table_lists.Load<uint>(((_79 + 64u) >> 5u) << 2u);
    uint _103 = asuint(heap_Buffer_float4(min(slot_T5_40, 999999u)).Load(min((gl_WorkGroupID.x + _61.x), 134217727u)).x);
    uint _136 = 4294967295u;
    uint _137 = 4294967295u;
    if (((_103 >> 27u) + 4294967295u) >= _73)
    {
        uint slot_T5_0 = table_lists.Load<uint>((_79 >> 5u) << 2u);
        uint _131 = asuint(heap_Buffer_float4(min(slot_T5_0, 999999u)).Load(min(((_103 & 134217727u) + _73), 134217727u)).x);
        _136 = _131 >> 16u;
        _137 = 65535u & _131;
    }

    uint _3652 = 65535u;
    bool _3653 = false;
    if (4294967295u != _137)
    {
        uint _175 = (_137 << 7u) + _136;
        uint slot_T5_e0 = table_lists.Load<uint>(((_79 + 224u) >> 5u) << 2u);
        uint shift_T5_e0 = view_shifts.Load<uint>((min((min(slot_T5_e0, 2097151u) << 2u), 2147483584u) >> 2u) * 4u);
        uint _182 = ((_137 * 12u) + shift_T5_e0) >> 2u;
        ByteAddressBuffer raw_T5_e0 = heap_ByteAddressBuffer(min(slot_T5_e0, 999999u));
        uint _195 = raw_T5_e0.Load<uint>(_182 * 4u);
        float _196 = asfloat(raw_T5_e0.Load<uint>((_182 + 1u) * 4u));

        uint slot_T4_e0 = table_lists.Load<uint>(((_110 + 224u) >> 5u) << 2u);
        uint _203 = asuint(heap_Buffer_float4(min(slot_T4_e0, 999999u)).Load(_175).x);

        bool early_ret = false;
        uint word0 = 0xf8003c00u;
        uint word2 = 0x0ffff800u;
        if (!((!(0.0f <= _196)) || (1073741823u < _203)))
        {
            uint slot_T5_1c0 = table_lists.Load<uint>(((_79 + 448u) >> 5u) << 2u);
            bool inplace_T5_1c0 = (slot_T5_1c0 >> 31u) != 0u;
            uint base_T5_1c0 = inplace_T5_1c0 ? (slot_T5_1c0 << 4u) : 0u;
            ByteAddressBuffer raw_T5_1c0 = heap_ByteAddressBuffer(min((inplace_T5_1c0 ? 606783u : slot_T5_1c0), 999999u));

            uint _cap = raw_T5_1c0.Load<uint>(((min((base_T5_1c0 + 112u), 2147483584u) >> 2u) + 2u) * 4u);
            uint _1972 = raw_T5_1c0.Load<uint>(((min((base_T5_1c0 + 64u), 2147483584u) >> 2u) + 3u) * 4u);

            uint slot_T4_380 = table_lists.Load<uint>(((_110 + 896u) >> 5u) << 2u);
            uint shift_T4_380 = view_shifts.Load<uint>((min((min(slot_T4_380, 2097151u) << 2u), 2147483584u) >> 2u) * 4u);
            ByteAddressBuffer raw_T4_380 = heap_ByteAddressBuffer(min(slot_T4_380, 999999u));
            uint cascade_count = raw_T4_380.Load<uint>(1836u + shift_T4_380);
            float _987 = asfloat(raw_T4_380.Load<uint>(1992u + shift_T4_380));

            uint _234 = _195 >> 26u;
            bool _448 = (4u & _234) == 0u;
            bool need_full = (_cap == 0u) || (cascade_count == 0u) || (cascade_count > 4096u);
            if (!need_full && !_448)
            {
                if ((8u & _234) != 0u)
                {
                    need_full = true;
                }
                else
                {
                    uint def_bits = raw_T5_1c0.Load<uint>(((min((base_T5_1c0 + 160u), 2147483584u) >> 2u) + 1u) * 4u);
                    float def_tmax = asfloat((0.0f <= asfloat(def_bits)) ? def_bits : 1176256512u);
                    // Bounds both fp32 rounding and the `1e-4` Site 2 origin nudge (L1447-1449).
                    need_full = (def_tmax >= 10000.0f) || ((_987 > 0.0f) && (def_tmax >= (10000.0f - ((_987 * 0.02f) + 1.0f))));
                }
            }

            _3652 = _1972;
            if (need_full)
            {
                float _238 = 0.5f + float((_195 >> 13u) & 8191u);
                float _240 = 0.5f + float(8191u & _195);
                uint slot_T5_a0 = table_lists.Load<uint>(((_79 + 160u) >> 5u) << 2u);
                uint shift_T5_a0 = view_shifts.Load<uint>((min((min(slot_T5_a0, 2097151u) << 2u), 2147483584u) >> 2u) * 4u);
                ByteAddressBuffer raw_T5_a0 = heap_ByteAddressBuffer(min(slot_T5_a0, 999999u));
                float _249 = asfloat(raw_T5_a0.Load<uint>(76u + shift_T5_a0));
                float _258 = asfloat(raw_T5_a0.Load<uint>(80u + shift_T5_a0));
                float _290 = mad((-0.0f) - (_258 + _258), _238, 1.0f);
                float _292 = mad(_249 + _249, _240, -1.0f);
                float _295 = mad(asfloat(raw_T5_a0.Load<uint>(40u + shift_T5_a0)), _292, mad(_290, asfloat(raw_T5_a0.Load<uint>(44u + shift_T5_a0)), asfloat(raw_T5_a0.Load<uint>(48u + shift_T5_a0))));
                float _355 = mad(asfloat(raw_T5_a0.Load<uint>(16u + shift_T5_a0)), _292, mad(_290, asfloat(raw_T5_a0.Load<uint>(20u + shift_T5_a0)), asfloat(raw_T5_a0.Load<uint>(24u + shift_T5_a0))));
                float _356 = mad(asfloat(raw_T5_a0.Load<uint>(28u + shift_T5_a0)), _292, mad(_290, asfloat(raw_T5_a0.Load<uint>(32u + shift_T5_a0)), asfloat(raw_T5_a0.Load<uint>(36u + shift_T5_a0))));
                bool _350 = _196 == 0.0f;
                float _352 = ((_295 == 0.0f) || _350) ? 0.0f : (_295 * _196);
                float _363 = ((_355 == 0.0f) || _350) ? 0.0f : (_355 * _196);
                float _367 = ((_356 == 0.0f) || _350) ? 0.0f : (_356 * _196);

                float _370 = mad(0.0002441704273223876953125f, float((_203 >> 13u) & 8191u), -1.0f);
                float _373 = mad(0.0002441704273223876953125f, float(8191u & _203), -1.0f);
                float _381 = (1.0f - abs(_373)) - abs(_370);
                float _383 = 1.0f - abs(_381);
                bool _386 = (0.0f < _383) || (0.0f > _383);
                float _392 = asfloat(2147483647u & asuint(_370)) - asfloat(2147483647u & asuint(_373));
                float _400 = asfloat(_386 ? asuint(mad(asfloat(_386 ? asuint(_392) : 65535u), asfloat(_386 ? asuint(1.0f / _383) : 0u), 1.0f)) : 65535u);
                float _407 = asfloat(_386 ? asuint((_400 == 0.0f) ? 0.0f : (0.785398185253143310546875f * _400)) : 0u);
                float _412 = (-0.0f) - _383;
                float _419 = sqrt(mad(_412, _383, 2.0f));
                float _421 = mad(_407, 0.15915493667125701904296875f, (-0.0f) - trunc((_407 == 0.0f) ? 0.0f : (0.15915493667125701904296875f * _407)));
                float _425 = (_421 == 0.0f) ? _421 : (_421 - round(_421));
                float _426 = _425 * 6.283185482025146484375f;
                float _429 = abs(_425);
                float _432 = (_429 == 0.25f) ? 0.0f : cos(_426);
                float _438 = ((_419 == 0.0f) || (_383 == 0.0f)) ? 0.0f : (_419 * _383);
                float _440 = mad(_412, _383, 1.0f);
                float _446 = (_429 == 0.5f) ? 0.0f : sin(_426);
                float _453 = (0.0f > _373) ? ((-0.0f) - abs(_432)) : asfloat(2147483647u & asuint(_432));
                bool _458 = _438 == 0.0f;
                float _460 = ((_453 == 0.0f) || _458) ? 0.0f : (_453 * _438);
                float _465 = (0.0f > _370) ? ((-0.0f) - abs(_446)) : asfloat(2147483647u & asuint(_446));
                float _471 = ((_465 == 0.0f) || _458) ? 0.0f : (_465 * _438);
                float _476 = (0.0f > _381) ? ((-0.0f) - abs(_440)) : asfloat(2147483647u & asuint(_440));

                bool _478 = false;
                uint _551 = 0u;
                if (_448)
                {
                    uint _193z = raw_T5_e0.Load<uint>((_182 + 2u) * 4u);
                    _478 = (117440512u & _193z) == 50331648u;
                    if (_478)
                    {
                        uint slot_T5_80 = table_lists.Load<uint>(((_79 + 128u) >> 5u) << 2u);
                        float _497 = heap_Buffer_float4(min(slot_T5_80, 999999u)).Load(_175).x;
                        uint _521 = min((base_T5_1c0 + 272u), 2147483584u) >> 2u;
                        float4 _534 = asfloat(uint4(
                            raw_T5_1c0.Load<uint>(_521 * 4u),
                            raw_T5_1c0.Load<uint>((_521 + 1u) * 4u),
                            raw_T5_1c0.Load<uint>((_521 + 2u) * 4u),
                            raw_T5_1c0.Load<uint>((_521 + 3u) * 4u)));
                        float _542 = mad(_534.y - _534.x, clamp(mad(_497, _534.z, _534.w), 0.0f, 1.0f), _534.x);
                        uint _545 = asuint(_542) | asuint(_497);
                        _551 = asuint(((_545 & 2147483647u) == 0u) ? asfloat(_545) : min(_542, _497));
                    }
                }
                float _562 = asfloat(((119u < _136) && (1u == (1u & _234))) ? ((_448 && _478) ? 1034147594u : 1017370378u) : _551);

                float ox_off = 0.0f;
                float oy_off = 0.0f;
                float oz_off = 0.0f;
                if (0.0f == _562)
                {
                    bool _565 = _367 == 0.0f;
                    float _598 = rsqrt(mad(_352, _352, mad(_363, _363, _565 ? 0.0f : (_367 * _367))));
                    bool _601 = _598 == 0.0f;
                    float _603 = ((_363 == 0.0f) || _601) ? 0.0f : (_363 * _598);
                    float _606 = (_565 || _601) ? 0.0f : (_367 * _598);
                    float _610 = ((_352 == 0.0f) || _601) ? 0.0f : (_352 * _598);
                    float _611 = (-0.0f) - asfloat(raw_T5_1c0.Load<uint>(((min((base_T5_1c0 + 96u), 2147483584u) >> 2u) + 1u) * 4u));
                    bool _614 = _611 == 0.0f;
                    ox_off = ((_603 == 0.0f) || _614) ? 0.0f : (_603 * _611);
                    oy_off = ((_606 == 0.0f) || _614) ? 0.0f : (_606 * _611);
                    oz_off = ((_610 == 0.0f) || _614) ? 0.0f : (_610 * _611);
                }
                float _658 = mad(_562, _460, _363) + ox_off;
                float _661 = mad(_562, _471, _367) + oy_off;
                float _664 = mad(_562, _476, _352) + oz_off;

                uint _719;
                float _727;
                float _730;
                float _733;
                if (!find_cascade(raw_T4_380, shift_T4_380, 1200u, 1292u, 1836u, _658, _661, _664, false, _719, _727, _730, _733))
                {
                    early_ret = true;
                }
                else
                {
                    float _1064 = mad(_664, _664, mad(_661, _661, (_658 == 0.0f) ? 0.0f : (_658 * _658)));
                    bool _1071 = sqrt(_1064) > abs(_987);
                    bool finite_ray = is_finite_bits(asuint(_658)) && is_finite_bits(asuint(_661)) && is_finite_bits(asuint(_664))
                        && is_finite_bits(asuint(_471)) && is_finite_bits(asuint(_460)) && is_finite_bits(asuint(_476));
                    if (!_1071 && finite_ray)
                    {
                        float _770 = mad(_730, 0.5f, 0.5f);
                        float _772 = mad(_727, 0.5f, 0.5f);
                        float _774 = mad(_733, 0.5f, 0.5f);
                        uint _927;
                        if ((1.0f >= _770) && (1.0f >= _772) && (1.0f >= _774)
                            && (0.0f <= _772) && (0.0f <= _770) && (0.0f <= _774)
                            && ((8u & _234) != 0u))
                        {
                            float _865 = asfloat(raw_T5_1c0.Load<uint>((min((base_T5_1c0 + 160u), 2147483584u) >> 2u) * 4u));
                            float _877 = load_shifted_clamped_f32(raw_T4_380, shift_T4_380, 1052u + (uint(int(float(_719))) << 4u));
                            float _882 = (_865 == 0.0f) ? 0.0f : (3.4641015529632568359375f * _865);
                            float _884 = 1.0f / float(raw_T4_380.Load<uint>(1032u + shift_T4_380));
                            float _889 = ((_882 == 0.0f) || (_877 == 0.0f)) ? 0.0f : (_882 * _877);
                            _927 = asuint(((_889 == 0.0f) || (_884 == 0.0f)) ? 0.0f : (_889 * _884));
                        }
                        else
                        {
                            _927 = raw_T5_1c0.Load<uint>(((min((base_T5_1c0 + 160u), 2147483584u) >> 2u) + 1u) * 4u);
                        }
                        uint _1066 = (0.0f <= asfloat(_927)) ? _927 : 1176256512u;
                        float _1491 = asfloat(_1066);

                        float _1609 = 0.0f;
                        if (!(_987 <= 0.0f))
                        {
                            float _1485 = mad(9.9999997473787516355514526367188e-05f, _460, _658);
                            float _1486 = mad(9.9999997473787516355514526367188e-05f, _471, _661);
                            float _1487 = mad(9.9999997473787516355514526367188e-05f, _476, _664);
                            bool _1592 = _1486 == 0.0f;
                            float _1601 = mad(_1487, _476, mad(_1485, _460, (_1592 || (_471 == 0.0f)) ? 0.0f : (_1486 * _471)));
                            float _1602 = (-0.0f) - mad(_1487, _1487, mad(_1485, _1485, _1592 ? 0.0f : (_1486 * _1486)));
                            _1609 = sqrt(mad(_1601, _1601, mad(_987, _987, _1602))) - _1601;
                        }
                        float _1610 = _1491 - _1609;
                        bool ran_site3 = 0.0f < _1610;
                        float _1708 = ran_site3 ? _1610 : _1491;
                        uint _3506 = _448 ? 0u : uint(10000.0f <= _1708);
                        if (_3506 != 0u)
                        {
                            word0 = 0xf800bc00u;
                        }

                        // `_cap == 0u` triggers `_1713 = (_cap <= _count23)` (L2181) -> L2875-3758.
                        if (_cap == 0u)
                        {
                            float _2364 = mad(-1.0f, _460, _658);
                            float _2365 = mad(-1.0f, _471, _661);
                            float _2366 = mad(-1.0f, _476, _664);
                            float _2367 = mad(-0.25f, _460, _2364);
                            float _2369 = mad(-0.25f, _471, _2365);
                            float _2370 = mad(-0.25f, _476, _2366);
                            uint _2379;
                            float _2387;
                            float _2390;
                            float _2393;
                            if (!find_cascade(raw_T4_380, shift_T4_380, 1588u, 1680u, 1840u, _2367, _2369, _2370, true, _2379, _2387, _2390, _2393))
                            {
                                early_ret = true;
                            }
                            else
                            {
                                if (!((1.0f < abs(_2387)) || (1.0f < abs(_2390)) || (1.0f < abs(_2393))))
                                {
                                    uint _2464 = raw_T4_380.Load<uint>(1420u + shift_T4_380);
                                    uint _2474 = raw_T4_380.Load<uint>(1424u + shift_T4_380);
                                    float _2475 = mad(_2393, 0.5f, 0.5f);
                                    float _2476 = mad(_2387, 0.5f, 0.5f);
                                    float _2486 = mad(_2390, 0.5f, 0.5f);
                                    float _2477 = float(_2474);
                                    float _2478 = float(_2464);
                                    float _2485 = ((_2477 == 0.0f) || (_2475 == 0.0f)) ? 0.0f : (_2477 * _2475);
                                    float _2494 = ((_2478 == 0.0f) || (_2486 == 0.0f)) ? 0.0f : (_2478 * _2486);
                                    float _2499 = ((_2478 == 0.0f) || (_2476 == 0.0f)) ? 0.0f : (_2478 * _2476);
                                    uint _2488 = uint(int(mad(_2477, _2475, -0.5f)));
                                    uint _2495 = uint(int(mad(_2478, _2476, -0.5f)));
                                    uint _2500 = uint(int(mad(_2478, _2486, -0.5f)));
                                    uint best_z = 4294967295u;
                                    uint best_y = 4294967295u;
                                    uint best_x = 4294967295u;
                                    uint best_w = 0u;
                                    for (uint dxi = 0u; dxi < 2u; ++dxi)
                                    {
                                        uint cx = _2495 + dxi;
                                        for (uint dyi = 0u; dyi < 2u; ++dyi)
                                        {
                                            uint cy = _2500 + dyi;
                                            for (uint dzi = 0u; dzi < 2u; ++dzi)
                                            {
                                                uint cz = _2488 + dzi;
                                                if ((cx < _2464) && (cy < _2464) && (cz < _2474) && (int(4294967295u) < int((cz | cx) | cy)))
                                                {
                                                    float w = corner_weight(cx, cy, cz, _2499, _2494, _2485, _460, _471, _476);
                                                    uint wu = asuint(w);
                                                    float bf = asfloat(best_w);
                                                    if (w > bf)
                                                    {
                                                        best_z = cz;
                                                        best_y = cy;
                                                        best_x = cx;
                                                    }
                                                    best_w = asuint((((wu | best_w) & 2147483647u) == 0u) ? asfloat(wu & best_w) : max(w, bf));
                                                }
                                            }
                                        }
                                    }
                                    if (4294967295u != best_x)
                                    {
                                        uint slot_T5_120 = table_lists.Load<uint>(((_79 + 288u) >> 5u) << 2u);
                                        uint idx_120 = ((best_z + (((_2464 * uint(float(_2379))) * _2464) * _2474)) + (_2474 * best_y)) + ((_2474 * best_x) * _2464);
                                        heap_RWBuffer_float4(min(slot_T5_120, 999999u))[min(idx_120, 134217727u)] = asfloat(64u).xxxx;
                                    }
                                }

                                float _2815 = (-1.0f) + _562;
                                word0 = (0xf8000000u | ((0u != _3506) ? 32768u : 0u)) | f32_to_f16_rne_abs(asuint(_2815));
                                word2 = 0x8ffff800u | (ran_site3 ? 536870912u : 0u);
                                if ((32.0f > _196) && (asfloat(raw_T5_1c0.Load<uint>((min((base_T5_1c0 + 160u), 2147483584u) >> 2u) * 4u)) >= _2815))
                                {
                                    uint _2885;
                                    float _2893;
                                    float _2896;
                                    float _2899;
                                    if (!find_cascade(raw_T4_380, shift_T4_380, 1200u, 1292u, 1836u, _2364, _2365, _2366, false, _2885, _2893, _2896, _2899))
                                    {
                                        early_ret = true;
                                    }
                                    else if (!((abs(_2893) > 1.0f) || (abs(_2896) > 1.0f) || (abs(_2899) > 1.0f)))
                                    {
                                        uint _2961 = raw_T4_380.Load<uint>(1032u + shift_T4_380);
                                        uint _2971 = raw_T4_380.Load<uint>(1036u + shift_T4_380);
                                        float _2997 = asfloat(raw_T5_1c0.Load<uint>(((min((base_T5_1c0 + 112u), 2147483584u) >> 2u) + 1u) * 4u));
                                        float _2999 = mad(_2899, 0.5f, 0.5f);
                                        float _3000 = mad(_2896, 0.5f, 0.5f);
                                        float _3001 = mad(_2893, 0.5f, 0.5f);
                                        uint _3002 = uint(float(_2885));
                                        float _3003 = float(_2971);
                                        float _3004 = float(_2961);
                                        float _3011 = ((_3003 == 0.0f) || (_2999 == 0.0f)) ? 0.0f : (_3003 * _2999);
                                        float _3017 = ((_3004 == 0.0f) || (_3000 == 0.0f)) ? 0.0f : (_3004 * _3000);
                                        float _3023 = ((_3004 == 0.0f) || (_3001 == 0.0f)) ? 0.0f : (_3004 * _3001);
                                        uint _3018 = uint(int(mad(_3003, _2999, -0.5f)));
                                        uint _3019 = uint(int(mad(_3004, _3001, -0.5f)));
                                        uint _3024 = uint(int(mad(_3004, _3000, -0.5f)));
                                        uint slot_T4_ec0 = table_lists.Load<uint>(((_110 + 3776u) >> 5u) << 2u);
                                        RWBuffer<float4> rw_T4_ec0 = heap_RWBuffer_float4(min(slot_T4_ec0, 999999u));
                                        for (uint dxi = 0u; dxi < 2u; ++dxi)
                                        {
                                            uint cx = _3019 + dxi;
                                            for (uint dyi = 0u; dyi < 2u; ++dyi)
                                            {
                                                uint cy = _3024 + dyi;
                                                for (uint dzi = 0u; dzi < 2u; ++dzi)
                                                {
                                                    uint cz = _3018 + dzi;
                                                    if ((cx < _2961) && (cy < _2961) && (cz < _2971) && (int(4294967295u) < int((cz | cx) | cy)))
                                                    {
                                                        if (0.0f < corner_weight(cx, cy, cz, _3023, _3017, _3011, _460, _471, _476))
                                                        {
                                                            uint idx_ec0 = ((cz + (((_2961 * _3002) * _2961) * _2971)) + (_2971 * cy)) + ((_2971 * cx) * _2961);
                                                            rw_T4_ec0[min(idx_ec0, 134217727u)] = _2997.xxxx;
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if (!early_ret)
        {
            uint _3634 = (_175 << 1u) + _175;
            uint slot_T5_160 = table_lists.Load<uint>(((_79 + 352u) >> 5u) << 2u);
            RWBuffer<float4> rw_T5_160 = heap_RWBuffer_float4(min(slot_T5_160, 999999u));
            rw_T5_160[_3634] = asfloat(word0).xxxx;
            rw_T5_160[1u + _3634] = asfloat(0xfffe03ffu).xxxx;
            rw_T5_160[2u + _3634] = asfloat(word2).xxxx;

            uint slot_T5_180 = table_lists.Load<uint>(((_79 + 384u) >> 5u) << 2u);
            heap_RWBuffer_float4(min(slot_T5_180, 999999u))[_175] = asfloat(0u).xxxx;

            _3653 = 65535u != _3652;
            if (_3653)
            {
                uint slot_T5_140 = table_lists.Load<uint>(((_79 + 320u) >> 5u) << 2u);
                heap_RWBuffer_float4(min(slot_T5_140, 999999u))[_175] = asfloat(_3652).xxxx;
            }
        }
    }

    // All lanes with `_3653` share the wave-uniform miss bin `_1972` (T5 + 0x1c0 byte 0x4c),
    // so the L4032-4068 per-bin waterfall collapses to a single WaveActiveBallot + atomic add.
    uint active_mask = WaveActiveBallot(_3653).x;
    if ((active_mask != 0u) && (_73 == firstbitlow(active_mask)))
    {
        uint slot_T5_100 = table_lists.Load<uint>(((_79 + 256u) >> 5u) << 2u);
        uint shift_T5_100 = view_shifts.Load<uint>((min((min(slot_T5_100, 2097151u) << 2u), 2147483584u) >> 2u) * 4u);
        uint _3700 = _3652 * 4u;
        uint _3714 = _3700 + shift_T5_100;
        uint _3723;
        heap_RWByteAddressBuffer(min(slot_T5_100, 999999u)).InterlockedAdd((min(((_3714 < shift_T5_100) ? _3700 : _3714), 2147483584u) >> 2u) * 4u, countbits(active_mask), _3723);
    }
}
