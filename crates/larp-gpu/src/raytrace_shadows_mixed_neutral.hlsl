// Neutral miss stub for 0873f80dd84a3c5c (compute: CS_RaytraceShadows_Mixed).
//
// Replaces the 3 TraceRayInline walks when LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1
// under soft-RT miss mode (`LARP_SOFT_RT=1`, `LARP_SOFT_RT_MISS=1`). Not listed
// in `OCCLUDED_WALKS` (`crates/larp-shader/src/emit/by_hash.rs:665`), so
// independent of `LARP_SOFT_RT_SUN_GI`.
//
// Derived verbatim from shaders/replace/0873f80dd84a3c5c.compute.hlsl (only RW
// resource is `RWBuffer<float4>` at L75; `_50[512]` at L86 is write-only
// `groupshared` scratch; L262 is a read; zero atomics):
//   - Site 2 (`_1353`, L414-460): miss gives `_1359 = false`, `_1360 = 0`,
//     `_1370 = false`, so the L442 branch is false -> `_1441 = false`,
//     `_1418 = false`.
//   - Sites 1 and 3 (`_1226` / `_1240`, L461-603): site 1 miss gives
//     `_1234 = false`, `_1235 = 0`, `_1236 = true`. Site 3 miss gives
//     `_1247 = false`, `_1248 = 0`, so L536 takes the `if` branch and skips the
//     `heap_RWBuffer_float4` write at L545. At L564, `_1236 == true` forces the
//     `if` branch regardless of `_1122`/`_1124` -> `_1440 = false`,
//     `_1418 = false`.
//   - With `_1418 == false` on all paths, the only remaining UAV write at L606
//     is unreachable. The shader is a pure no-op and binds no resources
//     (`t252`/`t253`/`t254`/`t255`/`u253` are all stripped by
//     `strip_unused_system_bindings`).

[WaveSize(32)]
[numthreads(32, 1, 1)]
void main()
{
}
