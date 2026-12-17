# Changelog

All notable changes to **AKURSE** are documented in this file.

## Unreleased

Engine update merging upstream **VODKA `v0.7.7`** (`6a4f304a`) with the AKURSE / AURA GTX 16-series and 6 GB VRAM changes (launcher stays on `1.0.0` until the next packaged release).

> **Upgrading from a `v0.7.6`-based build:** Keep your existing cache and allow a one-time shader translation and pipeline refresh on first launch. Compatible cached driver PSO blobs remain reusable.

### Upstream VODKA `v0.7.7` runtime merge
- Merged `v0.7.7` CPU and GPU hot-path optimizations (including `StagedMemo`, `FlatBundleCache`, `BundleRecordCache`, `TransientTableCache`, `CopyBatch`, ordered mixed barrier coalescing, and adaptive `sendprep` splitting).
- Adopted slot-reusing 4 MiB copy slabs (`LARP_COPY_SLAB_REUSE`), dedicated 4 MiB RT slabs, eligible prebuilt BLAS compaction, dynamic per-bin bind spare caps, elastic pager shrink, and persistent plain-ZLIB DirectStorage decoding cache.
- Integrated unified host/translator policy (`vendor::HostPolicy`, `TranslatorPolicy`) with per-profile translation digest manifests, startup/offline PSO journaling, shared water transmission replacement shaders (`6f225b641c5b0708.compute.hlsl`, `water_transmission.hlsli`), AVX2+FMA audio/Opus/XMA SIMD improvements, Photo Mode SDR PNG export, and per-stick sensitivity/response curve tuning.
- Preserved all AKURSE / AURA GTX 16xx and DXR 1.0 paths across the merge.

### Graphics, lighting, pacing & 6 GB VRAM
- Improved interior ambient lighting (`ambient_rdna1`) with depth-plane lookup at `(0, 688)`, D3D12 SRV `PlaneSlice` reading at word 6, interior stencil masking, and exterior sky-probe fill to prevent overexposure and daytime lighting conflicts.
- Added adaptive and foveated Variable Rate Shading (`vrs`, with same-size soft-reset and lock-free size rejection guard), optional async present queue (`presentqueue`), and opt-in barrier optimization passes.
- Gated `DemoteUploadedMode::Auto` shadow L0 upload demotion on active memory pressure (`include_slabbed`) to avoid unnecessary mid-frame hitching when headroom is available.
- Added frame-generation queue capping (`MOST_IN_LINE`) and idle trimming for spare present sets.
- Added opt-in shader translation passes (FP16, fast-math, register-pressure reduction, dominated pixel discard deduplication, wave/mesh tweaks, cloud/volumetric step tuning, and retired-shader revival), all wired into the translator cache-key policy.
- Note for `< 10 GiB` GPUs: `v0.7.7` reserves `768 MiB` in copy-placement admission by default; set `LARP_COPY_ADMIT_RESERVE_MB=0` if pairing with an explicit tight VRAM budget.

## 1.0.0 — 2026-12-16

Initial standalone public release of **AKURSE**, built on the VODKA `v0.7.6` compatibility layer and AURA GTX 16xx / DXR 1.0 optimizations.

### Launcher & design
- Set the default launcher theme (**Akurse**) to a minimalist monochrome graphite gray palette matching the clean flat layout, with a custom geometric `A` icon and matching in-game overlay palette.
- Kept all six additional color presets (`Ember`, `Obsidian`, `Paper`, `Zinc`, `Chalk`, `Ink`) and Palette Studio, with WCAG `>= 4.5:1` contrast checks across every preset.
- Added a custom multi-resolution application icon (`16×16` through `256×256`) and repository banner.
- Packaged the portable Windows launcher as `akurse-launcher.exe` inside `akurse-win64.zip` alongside the upstream-compatible `vodka.exe` runtime engine and `CREDITS.md`.
- Updated launcher app identifier (`app.akurse.port`), desktop shortcuts (`AKURSE.lnk`), portable marker support (`akurse-portable.txt` and `vodka-portable.txt`), and sidebar links (**GitHub** and **Releases**).
- Updated all 13 non-English launcher locales with the new AKURSE labels and renamed the bonus pack toggle to avoid third-party place names.
- Pointed the built-in updater, rollback list, and bug-report form exclusively at `akkurse/akurse-port` on GitHub and removed the external upstream mirror fallback so upstream releases cannot overwrite AKURSE.

### Graphics, lighting & VRAM (6 GB / GTX 16-series)
- Added the **AKURSE (GTX 16)** settings section with sensible defaults for non-RT / DXR 1.0 6 GB GPUs:
  - Light software ray-tracing mode (`Light` / `Full` / `Off`).
  - Interior ambient lighting replacement with configurable probe-grid quality (`Fast` / `Balanced` / `High`), anti-blotch handling, and shadow-flicker fixes.
  - Neutral RT shader stubs and optional neutral `Primary_GatherVBuffer_WithFar` stub.
  - Proactive 6 GB VRAM guard (near-band texture thinning inside the VRAM margin, shadow L0 upload demotion, and small-category retention so characters stay sharp).
  - Fast NVIDIA shader lowering (native `FMax`/`FMin`/`med3`/legacy-mul, derivative-free pixel wave skipping, lighter water temporal taps).
  - Optional dynamic detail distance (`LOD` scaling) and even frame pacing toggles.
- Fixed an issue where enabling the 6 GB VRAM guard forced 1080p UI scaling and caused oversized/cropped pause menus and HUD elements.

### CPU, memory & stability
- Added `LARP_DISABLE_D3D_BG_WORK` under **Low-overhead queue & barriers** to disable D3D12 background processing on the gameplay device (with non-fatal fallback on unsupported drivers).
- Kept async submission offload, scoped barriers, barrier coalescing, batched detiling, and fast handoff/DirectStorage waits enabled under **Low-overhead queue & barriers**.
- Integrated upstream performance and contention fixes on top of `v0.7.6`:
  - Per-thread read slots in page-watch tracking (with release/acquire ordering).
  - Per-thread affine allocator pools while preserving global idle-trim caps.
  - Cached promoted root-table slots and indexed pending promotion (`>= 48` items) with inline recording storage.
  - Streamed shadow piece merging, bounded idle mip read-pool trimming, reused submit-copy owner storage, and `LingerQueue` skip on texture events.
  - Striped Windows pipeline cache publish lock and cached stream summaries (without double-decoding unique uncached streams) plus quad shader warming.
- Preserved upstream `v0.7.2` shader/pipeline cache compatibility hashes so existing caches carry over cleanly.
