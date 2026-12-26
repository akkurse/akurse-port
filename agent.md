# AKURSE — Agent Engineering Guide (`agent.md`)

This document is the authoritative operating manual for AI coding agents and contributors working in the **AKURSE** repository (`akkurse/akurse-port`). Read the relevant sections before editing code, shaders, launcher UI, or release scripts.

---

## 1. Project Identity & Baseline

- **Project:** **AKURSE** — a standalone Windows x64 fork of an open-source Xbox Series compatibility layer, tuned specifically for **6 GB non-RT / DXR 1.0 GPUs** (such as NVIDIA GeForce GTX 16-series) with a minimalist monochrome gray desktop launcher.
- **License:** **GNU General Public License v3.0 or later** (`LICENSE`). Every distributed binary release must remain accompanied by complete corresponding source code (including build scripts, launcher, and replacement shader sources) and intact upstream attribution in `CREDITS.md`.
- **Current Release Baseline:** **AKURSE `v1.3.0`**
  - Runtime engine crate: `apps/larp` (`vodka.exe`), upstream **VODKA `v0.8.1`** (`da4549a7`) base + AKURSE / AURA GTX 16xx & 6 GB upgrades + zero-shader-rebuild `v1.3.0` runtime ports from VIctory Suspect `v2.3.0`, VIctory Bogdy `3.1.1 Deluxe`, PengVIn `v0.3.2`, and VODKA `v0.9.x` DirectStorage cache default-off behavior.
  - Desktop launcher: `launcher/` (`larp-launcher` `1.3.0`, packaged as `akurse-launcher.exe`, Tauri 2 + Vite/TypeScript, identifier `app.akurse.port`).
  - Portable release archive: `akurse-win64.zip` + `SHA256SUMS.txt` (built into `dist/`).
- **Primary Target Hardware:**
  - Windows 10/11 x64, x86-64-v3 CPU (AVX2, 6+ cores), 16 GB+ RAM.
  - Direct3D 12 GPU with Enhanced Barriers, Shader Model 6.6, Resource Binding Tier 3, 32-lane waves.
  - Default tuning targets **DXR Tier 1.0 / 6 GB VRAM** GPUs (GTX 1660 SUPER etc.); RTX GPUs are supported by disabling software-RT overrides in launcher settings; AMD RDNA 2+ support is experimental.

---

## 2. Non-Negotiable Compliance, Security & Privacy Rules

Violating any rule below blocks release or exposes the repository:

1. **Forbidden Commercial Title Strings:**
   - **Never** write the supported title's commercial name or numbered abbreviations anywhere in tracked files, comments, docs, UI labels, tests, or commit messages.
   - Always refer to it as **"the title"**, **"the supported title"**, or **"Xbox Series title"**.
   - `scripts/verify-release-gate.ps1` (`Assert-Repository`) scans diffs and untracked files against a strict forbidden-title regex and fails closed on any match.
2. **Zero Copyrighted Assets or Proprietary Binaries:**
   - Never commit game files, dumps, encryption keys, saves, shader caches, gameplay screenshots, or third-party proprietary SDK DLLs (`D3D12Core.dll`, FSR/XeSS/DLSS/Streamline/SDL3 binaries).
   - Optional third-party runtimes are downloaded strictly on demand with pinned SHA-256 verification via `launcher/src-tauri/src/runtimes.rs` or `scripts/get-runtimes.ps1`.
3. **Git Identity & Personal Data Hygiene:**
   - Never commit personal real names, personal email addresses, local OS usernames/home directory paths, tokens, or unredacted user logs.
   - Keep repo-local Git identity pinned to the project's public noreply address before committing:
     ```powershell
     git config --local user.name
     git config --local user.email
     ```
     Expected: `akkurse <84963229+akkurse@users.noreply.github.com>`. Never allow a global personal Git config to leak into commits.
4. **Updater & Distribution Isolation:**
   - `launcher/src-tauri/src/updater.rs` is locked to `REPO = "akkurse/akurse-port"` (`Source::GitHub` only).
   - Do **not** re-add external upstream mirror fallbacks. Updates must verify HTTPS GitHub release URLs, `SHA256SUMS.txt`, and matching `VODKA-BUILD-ID` stamps across `vodka.exe` and `akurse-launcher.exe`.
5. **No Unverified Claims:**
   - Never claim an in-game visual, lighting, streaming, or FPS fix works until confirmed via live testing, offline GPU/CPU replay, or automated tests. State clearly what was verified by build/tests vs. what requires in-game verification.

---

## 3. Repository Architecture

### 3.1 Top-Level Layout

| Path | Role |
|---|---|
| `apps/larp/` | Main CLI & runtime executable (`vodka.exe`, version `0.8.1`). Entry points for `run`, `translate`, `inspect`, `census`, `lib-exports`, shader compilation (`build.rs`), and title hooks. |
| `crates/` | 14 workspace Rust crates (`edition = "2024"`, `resolver = "3"`, `rust-version = "1.88"`). |
| `launcher/` | Separate Cargo + pnpm/Vite workspace for the Tauri 2 GUI (`akurse-launcher.exe`, version `1.3.0`). |
| `shaders/replace/` | 204 hand-written/adapted HLSL replacement shaders plus `.views`, `.tsrvs`, `.tuavs`, `.cbvs`, `.srvs`, `.interface` sidecars compiled into `target/shader-replace/` by `apps/larp/build.rs`. |
| `shaders/disabled/` | Parked/disabled replacement shaders (see `shaders/disabled/README.md`). |
| `scripts/` | Build, verification, runtime download, packaging, replay, and visual comparison scripts. |
| `docs/` | Technical docs (`cpu-replay.md`, `gpu-replay.md`, `frame-warp.md`, `visual-regression.md`) and `banner.png`. |
| `linux/` | Wine/Proton Linux packaging helper (`linux/README.md`). |
| `third-party/` | Bundled C sources (`libdeflate-1.27`, `opus-1.5.2`) compiled by `larp-deflate` / `larp-opus`. |
| `.github/` | CI workflow (`check.yml`), Linux workflow, issue/PR templates, anti-malware comment check. |

### 3.2 Workspace Crates (`crates/*`)

| Crate | Responsibility |
|---|---|
| `larp-core` | Shared config/path plumbing, diagnostics, logging, and common utilities (never writes user files into the repo). |
| `larp-pe` | Read-only PE32+ (x86-64) image and COFF import-library parser. |
| `larp-loader` | Native x86-64 PE loader, memory mapping, relocation, and import resolution for running title code in-process. |
| `larp-hle` | Xbox system API surface implementation (DirectStorage + persistent decode cache, audio/APU, XMA, GameInput, memory/placement, settings block, sync/waits). |
| `larp-gpu` | Core D3D12.X-on-D3D12 translation layer (~191 `.rs` + 17 `.hlsl` files): command recording, descriptor heaps, barriers, VRAM/cardmem/pager management, pipeline cache, upscalers, frame generation, VRS, RT/soft-RT, and ambient GI. |
| `larp-shader` | Console DXBC/GCN/RDNA-to-DXIL SM 6.6 shader translator (~80 `.rs` files), lowering passes, ray-query site substitution, and per-profile translation digest manifests (`translation/*.digests`). |
| `larp-formats` | Pure data format decoders/encoders (textures/detiling, XMA, BCPack helpers; no I/O). |
| `larp-pipeline` | Offline conversion, cache keys (`CacheKey`), and content pipeline helpers. |
| `larp-game` | Title-specific build identities, settings schema (`crates/larp-game/src/settings.rs`), and hook site definitions. |
| `larp-overlay` | Pure-CPU in-game UI renderer: translucent **F9** performance HUD, mouse-friendly **F10** settings menu, and top notices (no D3D12/OS dependencies; `larp-gpu` composites output, `larp-hle` feeds state). |
| `larp-ultrawide` | Bundled VI-Ultrawide (`v0.1.9`) arbitrary-aspect HUD scaling. |
| `larp-deflate` | Safe FFI wrapper around `third-party/libdeflate-1.27`. |
| `larp-opus` | Safe FFI wrapper around `third-party/opus-1.5.2` (with AVX2 SILK FIR acceleration). |
| `larp-tracy` | Optional Tracy profiler instrumentation (`--features tracy`). |

### 3.3 Key Hot-Path Modules in `crates/larp-gpu/src/`

- **Command recording & submission:** `draw.rs`, `list.rs`, `host.rs`, `submitahead.rs`, `presentqueue.rs`, `barriers.rs`, `indirect.rs`, `allocators.rs`.
- **Descriptors & heaps:** `descriptor.rs`, `descriptor/host.rs`, `descriptor/stage.rs`, `heaps.rs`, `renderopt.rs`, `tableslots.rs`, `tablefill.rs`.
- **Memory, streaming & 6 GB VRAM stability:** `cardmem.rs`, `pager.rs`, `poolheap.rs`, `shadow.rs`, `texevents.rs`, `texheap.rs`, `mips.rs`, `directslab.rs`, `ownedslab.rs`, `residency.rs`, `vram.rs`, `perf_flags.rs`.
- **Shaders & pipeline caching:** `shader_cache.rs`, `shader_replace.rs`, `retired_shaders.rs`, `pipeline.rs`, `pipeline/manifest.rs`, `pipeline/blobs.rs`, `pipeline/created.rs`, `pipeline/host.rs`, `vendor.rs`.
- **Non-RT / DXR 1.0 graphics & lighting:** `rt.rs`, `bvh.rs`, `ambient_rdna1.rs`, `ambient_rdna1.hlsl`, `*_neutral.hlsl`, `vrs.rs`, `vrs_adaptive.hlsl`, `vrs_foveated.hlsl`.
- **Upscaling, frame generation & pacing:** `dlss.rs`, `dlssfg.rs`, `fsr.rs`, `fsrfg.rs`, `ffx.rs`, `xess.rs`, `xefg.rs`, `streamline.rs`, `reflex.rs`, `framewarp.rs`, `hdr.rs`, `sharpen.rs`.

### 3.4 Launcher Architecture (`launcher/`)

- **Backend (`launcher/src-tauri/`):**
  - Separate Cargo workspace (`[workspace]` in `launcher/src-tauri/Cargo.toml`) — must be tested with `--manifest-path launcher/src-tauri/Cargo.toml`.
  - Key modules: `config.rs`, `process/environment.rs` (canonical mapping of launcher settings to `LARP_*`/`VODKA_*` env vars and CLI args), `process/preparation.rs`, `updater.rs` (+ `history.rs`, `install.rs`), `runtimes.rs`, `pcsetup/`, `hardware.rs`, `budget.rs`, `diagnostics/` (including `redact.rs`), `save_import/`, `platform/{windows,linux}/`.
- **Frontend (`launcher/src/`):**
  - Vanilla TypeScript + Vite (`tsc --noEmit && vite build`). Tauri embeds `launcher/dist/` at compile time — **always rebuild the frontend before running launcher Rust tests or building `akurse-launcher.exe`**.
  - Key files: `controls.ts`, `palette.ts` (7 presets: `Akurse` default monochrome graphite, `Ember`, `Obsidian`, `Paper`, `Zinc`, `Chalk`, `Ink` + Palette Studio), `vram-model.json`, `i18n.ts`, `locales/*.ts` (**13 non-English locales**), `pages/{play,settings,mods,keybinds,logs,system,saves,first-run}.ts`.
  - Automated checks (`launcher/tests/*.test.mjs`): includes `theme-contrast.test.mjs` (WCAG `>= 4.5:1`), `localization.test.mjs` (verifies every string across all 13 locales), `budget.test.mjs`, `rollback.test.mjs`, `settings-sections.test.mjs`, `ui.test.mjs`.

---

## 4. AKURSE Subsystems & Critical Invariants

### 4.1 Software Ray Tracing & Neutral RT Stubs (DXR 1.0)

- GPUs below DXR Tier 1.1 (such as GTX 16-series at Tier 1.0) cannot run inline `RayQuery` against host acceleration structures.
- Controlled via launcher **Settings → AKURSE (GTX 16)** (`auraRayTracing` / `auraPrimaryGatherNeutral`):
  - `LARP_SOFT_RT=1`: skips host BVH builds and runs software-emulated/miss paths.
  - `LARP_SOFT_RT_MISS=1`: answers misses for soft-RT walks (except `OCCLUDED_WALKS` in `crates/larp-shader/src/emit/by_hash.rs`, currently `0xf607_780a_a8e5_02d0` `IrradianceCache_ShadowTrace_WithFar`, which answers hit to prevent daytime sun blowouts indoors; `LARP_SOFT_RT_SUN_GI=1` restores miss).
  - `LARP_SOFT_RT_NO_MEMORY=1`: replaces RT fault readback / `RtWhole` memory with a 16 KiB default-heap fault sink (large VRAM saving on 6 GB cards).
  - `LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL=1`: activates **12 embedded neutral DXIL stubs** (`crates/larp-gpu/src/*_neutral.hlsl`, compiled by `crates/larp-gpu/build.rs`) replacing **13 RT shaders** (`irradiance_shadow_neutral.dxil` covers both `IrradianceCache_ShadowTrace` and `IrradianceCache_ShadowTrace_WithFar`, respecting `LARP_SOFT_RT_SUN_GI`).
- **Invariant:** In `launcher/src-tauri/src/process/environment.rs`, all shader-translation-affecting switches (`LARP_SOFT_RT`, `LARP_SOFT_RT_MISS`, `LARP_SOFT_RT_PRIMARY_GATHER_NEUTRAL`, `LARP_HOST_FLOAT`, `LARP_PIXEL_WAVE_SKIP`, `LARP_WATER_TAPS`) **must** be set before `if kind == Kind::Shaders { return Ok(child); }` so offline **Prepare shaders** matches live Play cache keys.

### 4.2 Dynamic Ambient GI (`ambient_rdna1.rs` + `ambient_rdna1.hlsl`)

- Provides dynamic indirect diffuse GI, depth-crease AO, indoor volumetric air/alpha caps, missed-reflection caps, and exterior sky-probe fill when hardware RT is unavailable.
- Compiled at build time by `crates/larp-gpu/build.rs` using `dxc.exe` (`cs_6_6 -O3`) across 3 presets (`fast`, `balanced`, `high`).
- **Tracked title roles & descriptor slots (`crates/larp-gpu/src/ambient_rdna1.rs`):**
  - `Role::Radiance` (`CS_CacheScreenSpaceRadiance`): `RADIANCE = (1, 16)`
  - `Role::Resolve { cb }` (`CS_ScreenProbes_TemporalResolve*`): `LIGHT = (1, 176)`, `LIGHT_CB = (1, 184)`, `DEPTH = (0, 688)` (legacy fallback `(0, 464)` only if non-stencil), `STENCIL = (0, 464)` (`.g & 0x08` = interior bit)
  - `Role::Air` (`CS_AccumulateLocalLightInscatteringVolume`): `AIR = (1, 32)`
  - `Role::Alpha` (`CS_SpatialFilterAlpha`): `ALPHA = (1, 24)`
  - `Role::Reflect` (`CS_RayMiss_de6b91a6`): `REFLECT = (1, 104)`, `SKY_PROBE = (0, 832)` (`R9G9B9E5` 6-slice cube)
- **Critical D3D12 Struct Layout Pitfall (Already Fixed — Do Not Regress):**
  - In `D3D12_SHADER_RESOURCE_VIEW_DESC`, `Anonymous` starts at byte offset `16` (word `4`, after a 4-byte padding word at index `3`). Therefore `Texture2D.MipLevels` is **word 5** and `Texture2D.PlaneSlice` is **word 6**. Reading word 5 misclassifies single-mip depth SRVs as stencil and silently disables `Role::Resolve`! Always verify via `std::mem::offset_of!` and `ambient_rdna1::tests::distinguishes_depth_and_stencil_views`.
- **Key env vars:**
  - Default v1 path: `LARP_RDNA1_AMBIENT` (`1.25` default in launcher; `0`/`off` disables; `constant:<f>`), `LARP_RDNA1_AMBIENT_QUALITY` (`fast`/`balanced`/`high`), `LARP_RDNA1_AMBIENT_SHADE` (`strength,radius`), `LARP_RDNA1_AMBIENT_AIR` (`1.5`), `LARP_RDNA1_AMBIENT_ALPHA` (`1.0`, clamped `<= 1.0`), `LARP_RDNA1_AMBIENT_REFLECT` (`0.75`), `LARP_RDNA1_AMBIENT_MOST` (`1.0`), `LARP_RDNA1_AMBIENT_SKY` (`0.35`).
  - Opt-in v2 path: `LARP_AMBIENT_V2=1` with `LARP_AMBIENT_SHADE_LIFT`, `LARP_AMBIENT_AO`, `LARP_AMBIENT_BOUNCE`, `LARP_AMBIENT_HEMI`.

### 4.3 6 GB VRAM Stability, Streaming & HUD Scaling

- Under `auraVramGuard = true`, the launcher sets:
  - `LARP_CARD_OVER_MOST=3` (proactive near-band texture thinning inside the VRAM margin; stock VODKA default is `2`).
  - `LARP_SOFT_RT_NO_MEMORY=1`
  - `LARP_ALIAS_OWN=""` (disables R11G11B10 isolation in `poolheap::AliasPolicy`).
  - `LARP_SHADOW_DEMOTE_UPLOADED_L0=1` (pressure-gated in `v1.1.0+` via `include_slabbed` to avoid hitches when headroom exists).
  - `LARP_ALLOCATOR_RESETS=0`
- **CRITICAL HUD / Menu Scaling Invariant:**
  - **Never** set `LARP_UI_1080P=1` under `auraVramGuard` (explicitly `.env_remove("LARP_UI_1080P")` in `environment.rs`). The title's pause menu and HUD are authored for `3840x2160`; forcing 1080p UI plane scales menus ~2× and clips edges for only ~74 MiB saved.
- **Copy-Placement Admission Reserve (`LARP_COPY_ADMIT_RESERVE_MB`):**
  - Upstream `v0.7.7+` reserves `768 MiB` in copy-placement admission by default on `< 10 GiB` GPUs. When pairing with a tight manual `--card-budget`, `LARP_COPY_ADMIT_RESERVE_MB=0` removes the extra reserve.
- **Streaming & Pop-In Pitfalls:**
  - Setting `--stream-budget` too low (e.g. `1000` MB) shrinks category budgets by ~4× and triggers low-poly models/missing walls on scene transitions. Leave `streamBudget` empty (**Auto**, ~1/3 of process/card budget on `< 10 GiB` GPUs) or use `>= 1500` MB, paired with `auraKeepSmall` (`LARP_STREAM_KEEP_SMALL=64`).
  - In `settings.ini`, `small_cull_threshold = 4` combined with `draw_scale = 50%` and `lod_scale = 0.5` aggressively hides thin walls/props; keep `small_cull_threshold <= 1`, `lod_scale >= 0.75`, and `max_tex_upgrades_per_frame` around `10–20` if testing pop-in.

### 4.4 Opt-In VRS (`vrs.rs`) & Async Present Queue (`presentqueue.rs`)

- **Variable Rate Shading (`crates/larp-gpu/src/vrs.rs`):**
  - Disabled by default (`LARP_VRS=off`). Supports Tier 1 (`1x2`, `2x1`, `2x2`) and Tier 2 (`adaptive`, `foveated`, 16×16 tiles).
  - **Strict Barrier Contract:** The private `R8_UINT` shading-rate image uses **legacy `ResourceBarrier` exclusively** (`SHADING_RATE_SOURCE <-> UNORDERED_ACCESS`) and must never be mixed with Enhanced Barriers. Title color/depth textures remain in Enhanced Barrier `NON_PIXEL_SHADER_RESOURCE`.
  - All `LARP_VRS*` env vars belong in `RUNTIME_ONLY` (`pipeline/manifest.rs`) so shader/PSO caches are unaffected.
- **Async Present Queue (`crates/larp-gpu/src/presentqueue.rs`):**
  - Opt-in (`LARP_PRESENT_QUEUE=1`, `LARP_PRESENT_SETS=3..=5`, default `4`). Automatically skipped when Streamline or XeSS FG owns presentation.

### 4.5 Low-Overhead Queue & Barriers (`auraLowOverhead`)

- Enables `LARP_SUBMIT_AHEAD=1`, `LARP_STRIPED_SWEEP=1`, `LARP_SUBRENDER_FAST_POP=1`, `LARP_COPY_SINGLE_DRAIN=1`, `LARP_BUFOBJ_DIRTY=1`, `LARP_DISABLE_D3D_BG_WORK=1` (disables D3D12 background processing on the gameplay device to avoid `nvwgf2umx.dll` `SetPipelineState` crashes, with non-fatal fallback), `VODKA_SCOPED_BARRIERS=1`, `VODKA_BATCH_DETILE=1`, `VODKA_TPAGE_CURSOR=1`, `VODKA_BARRIER_COALESCE_V2=1`, `VODKA_HANDOFF_FAST_WAIT=1`, `VODKA_DSTORAGE_FAST_WAIT=1`, and `LARP_THIN_THREADS=4` when `subrenderWorkers == 0`.

### 4.6 Frame Generation Limits & Runtime Switches (`v1.3.0`)

- **Built-in MVFG (`mvfg.rs`, `mvfg.hlsl`, `frame_generator = mvfg`, ID `4`):** Vendor-free motion-vector frame generation on any D3D12 GPU, **2×–6×** (no vendor runtime required; `LARP_MVFG_OFF` disables comparison rules).
- **AMD FSR FG (`fsrfg.rs`, ID `2`):** Works on any D3D12 GPU, max **2×** (1 generated frame per real frame).
- **Intel XeSS FG (`xefg.rs`, ID `3`):** Intel's `libxess_fg.dll` caps non-Intel GPUs (NVIDIA/AMD) at **2×**; 3×/4× requires Intel Arc.
- **NVIDIA DLSS FG / MFG-Unlocker (`dlssfg.rs`, `streamline.rs`, ID `1`):** Requires RTX hardware; does not run on GTX 16-series.
- **Adaptive FG pause (`fgadapt.rs`):** Opt-in (`LARP_FG_ADAPT=1`, `LARP_FG_ADAPT_MIN_BASE`, `LARP_FG_ADAPT_HOLD_MS`, `LARP_FG_ADAPT_MAX_HZ`) for FSR and MVFG.
- **Stability & VRAM runtime-only switches:** `LARP_VRAM_ZONES=1` (set under `aura_vram_guard`; keeps `LARP_UI_1080P` unset), `LARP_SAFE_AFTER_LOSS` (default on; preserves `LARP_SOFT_RT*` and `LARP_RDNA1_AMBIENT*`), `LARP_KEPT_AGAIN`, `LARP_ZERO_RETRY` (auto-on `< 10 GiB`), `LARP_HAIR_TABLES`, `LARP_STICKY_KEYS_GUARD` (default on), `LARP_KIND_LOOKUP_GUARD`, `LARP_SCRIPT_GUARD`, `LARP_PARACHUTE_GUARD`, `LARP_CRASH_GUARD`, `LARP_JOIN_WAKE`, `LARP_PHASE_QUEUE_WAIT` (default on), `LARP_LIGHTING_FIRST` (opt-in), and `pengvin` title guards (`LARP_TITLE_GUARDS`). All registered in `RUNTIME_ONLY` (`crates/larp-gpu/src/pipeline/manifest.rs`).

---

## 5. Shader Translation, Replacements & Cache Compatibility

### 5.1 Cache Formats & Guards

- **On-disk formats** guarded by `crates/larp-gpu/tests/v072_cache_compat.rs`:
  - Shader cache: `VSH5` (`crates/larp-gpu/src/shader_cache.rs`)
  - Warm manifest: `warm-manifest-v2-` / `VICMAN02` (`crates/larp-gpu/src/pipeline/manifest.rs`)
  - Driver pipeline blobs: `VICBLOB1` (`crates/larp-gpu/src/pipeline/blobs.rs`)
  - Pipeline/shader journals: `VICPSOS1` / `VICPSHD1` (`crates/larp-gpu/src/pipeline/created.rs`)
- **Rule for new `LARP_*` / `VODKA_*` environment variables:**
  - If the variable **does NOT affect** shader translation or pipeline descriptions (pure runtime recording, scheduling, memory budget, VRS, ambient GI, present queue, diagnostics): add it to `RUNTIME_ONLY` in `crates/larp-gpu/src/pipeline/manifest.rs` and add/extend a unit test verifying `Parts::identity()` stays unchanged.
  - If the variable **DOES affect** translated DXIL output: register it in `SWITCHES` (`crates/larp-shader/src/lib.rs`) or `LATER_SWITCHES` (`crates/larp-shader/src/emit/key.rs`), wire it into `EffectiveSettings`, and test key sensitivity in `crates/larp-shader/tests/key.rs`.
  - Keep experimental shader lowering passes (`LARP_FP16_*`, `LARP_TURING_FAST_MATH`, `LARP_REG_PRESSURE_OPT`, `LARP_GFX_REG_OPT`, `LARP_CLOUD_SUN_STEPS`, `LARP_VOL_MIN_STEP`, etc.) **opt-in by default** so existing users' warm shader caches remain valid across upgrades.

### 5.2 Replacement Shaders (`shaders/replace/`)

- Read `shaders/replace/README.md` in full before editing any replacement shader.
- **Core rules:**
  1. Replace code only — never bind anything outside the translation's declared interface (except declared `.views` RTAS slots `t248..t251` and `.interface` for untranslatable shaders).
  2. **Never** embed `[RootSignature(...)]` in replacement HLSL (`RTS0` chunks are rejected at load time).
  3. Keep `shaders/replace/` compiled via `apps/larp/build.rs` into `target/shader-replace/`; a broken HLSL fails the Cargo build.
  4. Never ship retired/broken replacements: `crates/larp-gpu/src/retired_shaders.rs` (`const RETIRED`) is parsed directly by `scripts/build-release.ps1` and `v072_cache_compat.rs` to exclude them from packages.
  5. Note on `LARP_SOFT_RT=1`: replacements that trace host RT structures are skipped automatically (`skipped=64` in logs) so software/neutral walks run instead.

---

## 6. Build, Test & Release Workflows (Windows)

### 6.1 Prerequisites

- **Rust:** Toolchain pinned in `rust-toolchain.toml` (`1.98.1`, target `x86_64-pc-windows-msvc`, components `rustfmt`, `clippy`).
- **C++ Toolchain:** Visual Studio Build Tools (x64 MSVC, `vcvars64.bat`).
- **DXC:** Windows SDK x64 `dxc.exe` (or Vulkan SDK `dxc.exe`, or explicit `$env:DXC`).
- **Frontend:** Node.js 24+ and `pnpm` (or `corepack pnpm` with `$env:COREPACK_ENABLE_AUTO_PIN = '0'`).
- **Python:** Python 3.10+ (for `scripts/replay_stats.py`, `scripts/visual_compare.py`, and optional Linux packaging).

### 6.2 Critical Windows & PowerShell 5.1 Gotchas

1. **Non-ASCII user profile paths (`libmimalloc-sys` `C1083` error):**
   - `mimalloc` (`libmimalloc-sys`) generates `#include "<CARGO_HOME>/.../static.c"` in UTF-8; MSVC `cl.exe` on non-UTF-8 Windows locales mojibakes non-ASCII characters unless `/utf-8` is passed.
   - **Always set `$env:CL = '/utf-8'`** before invoking `cargo` / `scripts/build-release.ps1` on non-ASCII Windows profiles!
2. **PowerShell 5.1 syntax:**
   - Do **not** use `&&`, `||`, or `?:`. Use `;` and explicitly check `$LASTEXITCODE`.
   - Native tools (`cargo`, `pnpm`, `git`) emit progress to stderr; under `$ErrorActionPreference = 'Stop'`, wrap calls or judge strictly by `$LASTEXITCODE` (see `Invoke-Check` in `scripts/check.ps1`).
   - When calling `cmd /c` with `vcvars64.bat`, `Set-Location -LiteralPath <repo>` in PowerShell first and pass ASCII relative paths inside the `cmd /c` string.
3. **Never touch running binaries:**
   - Before compiling into a deployed directory or copying `vodka.exe` / `akurse-launcher.exe`, verify neither process is running:
     ```powershell
     Get-Process -Name 'vodka','akurse-launcher' -ErrorAction SilentlyContinue
     ```

### 6.3 Verification Commands (No Game Files Required)

```powershell
$env:CL = '/utf-8'

# Full CI-equivalent check (runtime + launcher UI + launcher Rust tests)
.\scripts\check.ps1

# Scoped checks
.\scripts\check.ps1 -Scope Runtime
.\scripts\check.ps1 -Scope Launcher

# Targeted GPU unit tests (fast iteration)
cargo test --locked -p larp-gpu --lib ambient_rdna1 -- --nocapture
cargo test --locked -p larp-gpu --lib vrs -- --nocapture
cargo test --locked -p larp-gpu --lib shader_cache::tests -- --nocapture

# Cache compatibility guard (add `-- --skip shipped_replacements` before full build)
cargo test --locked -p larp-gpu --test v072_cache_compat

# Launcher frontend tests & build (required before launcher Rust tests!)
Push-Location launcher
$env:COREPACK_ENABLE_AUTO_PIN = '0'
corepack pnpm install --frozen-lockfile
corepack pnpm run test
corepack pnpm run build
Pop-Location

# Launcher Rust tests
cargo test --manifest-path launcher\src-tauri\Cargo.toml --locked

# Packaging & issue-log script tests
.\scripts\tests\build-release.ps1
node --test scripts/tests/issue-logs.test.mjs
```

*(Note: `scripts/check.ps1` checks `dist\vodka-win64\shader-replace` if present, whereas `scripts/build-release.ps1` stages `dist\akurse-win64\shader-replace`. To test a packaged AKURSE tree explicitly, set `$env:VODKA_SHADER_REPLACE_DIR = '<repo>\dist\akurse-win64\shader-replace'` and run `v072_cache_compat`.)*

### 6.4 Build Profiles & Release Packaging

- **Cargo profiles (`Cargo.toml`):**
  - `dev`: `opt-level = 2` on dependencies (`[profile.dev.package."*"]`).
  - `release`: `lto = "fat"`, `codegen-units = 1`, `debug = "line-tables-only"`. Official builds also pass `RUSTFLAGS='-C target-cpu=x86-64-v3'` and `VODKA_BUILD_ID='<commit12>-<yyyyMMddHHmmss>'`.
  - `diag`: `cargo build --profile diag -p larp --features diagnostics` (enables debug logging, frame captures, D3D12 debug layer, scripted keys).
  - `tracy`: `cargo build --profile tracy -p larp --features tracy` (Tracy profiling).
- **Single-binary release rebuild of `vodka.exe` (fast local testing):**
  ```powershell
  $env:CL = '/utf-8'
  $env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
  $env:CARGO_PROFILE_RELEASE_LTO = 'fat'
  $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '1'
  $env:VODKA_BUILD_ID = "$(git rev-parse --short=12 HEAD)-$((Get-Date).ToUniversalTime().ToString('yyyyMMddHHmmss'))"
  cargo build --release --locked -p larp --target x86_64-pc-windows-msvc
  ```
  Output: `target\x86_64-pc-windows-msvc\release\vodka.exe` (expect ~8–15 min with fat LTO).
- **Full portable release packaging:**
  ```powershell
  $env:CL = '/utf-8'
  .\scripts\build-release.ps1 -SkipInstaller
  ```
  - Refuses uncommitted changes unless `-AllowDirty` is passed (for local test builds only).
  - Enforces exact version parity across **all five** locations:
    1. `launcher/src-tauri/Cargo.toml`
    2. `launcher/src-tauri/Cargo.lock`
    3. `launcher/src-tauri/tauri.conf.json`
    4. `launcher/package.json`
    5. Top `## X.Y.Z` heading in `CHANGELOG.md`
  - Verifies that both `vodka.exe` and `akurse-launcher.exe` embed the exact same `VODKA-BUILD-ID:<commit12>-<yyyyMMddHHmmss>;` stamp before and after zipping into `dist\akurse-win64.zip` + `dist\SHA256SUMS.txt`.

---

## 7. Coding Standards & Diagnostics

### 7.1 Rust & HLSL Conventions

- **Workspace lints (`Cargo.toml`):** `unsafe_op_in_unsafe_fn = "deny"`, `unused_must_use = "deny"`, `clippy::all = "warn"`.
- Keep every `unsafe` block minimal and preceded by a concrete `// SAFETY:` comment justifying pointer validity, COM lifetime (`list.keep(...)`), and bounds.
- New runtime optimizations should default safely and be toggleable via `LARP_*` env vars (follow `crates/larp-gpu/src/perf_flags.rs`: trim whitespace and honor `0`/`off`).
- Keep `crates/larp-overlay` strictly free of D3D12/OS dependencies.
- For launcher frontend edits:
  - Avoid CSS `background`/`color` transitions on chrome/sidebar buttons that cause first-frame WebView2 flashes.
  - Keep all 7 theme presets passing `launcher/tests/theme-contrast.test.mjs` (`>= 4.5:1`).
  - Update all 13 files in `launcher/src/locales/*.ts` whenever adding/renaming UI strings, then run `corepack pnpm run test`.

### 7.2 Live Log & Replay Diagnostics

- Offline tools documented in:
  - `docs/cpu-replay.md` — offline descriptor-table replay
  - `docs/gpu-replay.md` — offline GPU replay & `scripts/replay_stats.py`
  - `docs/visual-regression.md` — automated screenshot comparison (`scripts/visual_compare.py`)
  - `docs/frame-warp.md` — Frame Warp architecture and experiments
- When diagnosing a live session from `logs/launcher.log`, check in order:
  1. `VODKA-BUILD-ID:` — confirm the exact build running.
  2. `host device:` & `host ray tracing:` — confirm GPU adapter, VRAM budget, DXR tier, and `LARP_SOFT_RT*` / neutral stubs active.
  3. `RDNA1 dynamic GI active` — verify `role=Resolve`, `depth_slot=(0, 688)`, `depth_fmt` (non-stencil), `has_stencil=true`, and `has_sky_probe`.
  4. `card memory summary` & `streaming pressure:` — inspect `card_mb`, `budget_mb`, `target_mb`, `min_headroom_mb`, `refused`, `level` (`0..4`), and `streamed memory:` category budgets.
  5. `fps, ... dropped per frame:` — distinguish GPU bottleneck vs. CPU prep vs. missing/compiling pipelines.
  6. `shader replaced` / `shader replacement refused` — verify replacement shaders loaded cleanly.

---

## 8. Upstream Merge Checklist (VODKA / AURA)

When merging a newer upstream VODKA release onto `main`:

1. **Preserve AKURSE / AURA GTX 16xx & 6 GB paths:**
   - `crates/larp-gpu/src/ambient_rdna1.{rs,hlsl}` (including `(0, 688)` depth lookup, word-6 `PlaneSlice`, interior stencil masking, exterior sky-probe fill, and opt-in `LARP_AMBIENT_V2`).
   - All 12 embedded neutral RT stubs (`crates/larp-gpu/src/*_neutral.hlsl`) and `OCCLUDED_WALKS` (`0xf607_780a_a8e5_02d0`).
   - `crates/larp-gpu/src/vrs.rs` + `vrs_{adaptive,foveated}.hlsl` and `crates/larp-gpu/src/presentqueue.rs`.
   - `LARP_CARD_OVER_MOST`, `LARP_STREAM_KEEP_SMALL`, `LARP_COPY_ADMIT_RESERVE_MB`, `LARP_DISABLE_D3D_BG_WORK`, pressure-gated `DemoteUploadedMode::Auto`, and FG queue capping / idle present-set trimming.
   - `environment.rs` must keep `.env_remove("LARP_UI_1080P")` under `aura_vram_guard`.
2. **Preserve AKURSE branding & updater isolation:**
   - `launcher/src-tauri/src/updater.rs` stays locked to `akkurse/akurse-port` (`Source::GitHub` only).
   - `Akurse` monochrome preset stays default in `launcher/src/palette.ts` and `launcher/src-tauri/tauri.conf.json` keeps `productName = "AKURSE"`, `identifier = "app.akurse.port"`.
   - `scripts/build-release.ps1` continues producing `akurse-win64.zip` with `akurse-launcher.exe` + `vodka.exe`.
3. **Update attribution & docs:**
   - Record merged upstream version/commit in `CHANGELOG.md` and new upstream contributors/projects in `CREDITS.md`.
   - Verify version parity across all 5 files (`Cargo.toml`, `Cargo.lock`, `tauri.conf.json`, `package.json`, `CHANGELOG.md`).
4. **Run full verification before tagging:**
   - `.\scripts\check.ps1`
   - `.\scripts\tests\build-release.ps1`
   - `node --test scripts/tests/issue-logs.test.mjs`
   - Forbidden-title & privacy scan across the entire diff.
   - `.\scripts\build-release.ps1 -SkipInstaller` and verify `SHA256SUMS.txt` matches `dist\akurse-win64.zip`.

---

## 9. Краткая памятка (Русский)

- Репозиторий **AKURSE** (`akkurse/akurse-port`, GPL-3.0-or-later) — самостоятельный форк на базе движка **VODKA `v0.8.1`** + оптимизаций **AURA** для видеокарт с **6 ГБ памяти без аппаратного RT (`DXR 1.0`, GTX 16xx)** и минималистичного серого лаунчера (`akurse-launcher.exe`).
- **Жёсткие правила:** никаких коммерческих названий игры (проверяется скриптом релиза), никаких файлов/ключей/кэшей/скриншотов игры и проприетарных DLL в репозитории, никаких личных имён, почт и локальных путей пользователя в коммитах (локальный автор git — `akkurse <84963229+akkurse@users.noreply.github.com>`).
- **Перед сборкой на Windows с кириллицей в имени пользователя** обязательно задавай `$env:CL = '/utf-8'` (иначе падает сборка `libmimalloc-sys`).
- **Не перезаписывай** `vodka.exe` и `akurse-launcher.exe`, пока запущена игра или лаунчер.
- **Перед релизом** прогоняй `.\scripts\check.ps1`, `.\scripts\tests\build-release.ps1`, `node --test scripts/tests/issue-logs.test.mjs` и собирай архив через `.\scripts\build-release.ps1 -SkipInstaller` с синхронизацией версий во всех 5 файлах.
