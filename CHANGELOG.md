# Changelog

All notable changes to **AKURSE** are documented in this file.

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
