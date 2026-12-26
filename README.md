<p align="center">
  <img src="docs/banner.png" alt="AKURSE" width="100%">
</p>

<p align="center">
  <strong>AKURSE</strong> — a standalone Windows x64 fork of an open-source Xbox Series compatibility layer, tuned for <strong>6 GB non-RT / DXR 1.0 GPUs</strong> (such as NVIDIA GeForce GTX 16-series) with a minimalist monochrome gray launcher.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-52525b.svg?style=flat-square" alt="GPL-3.0-or-later"></a>
  <a href="https://github.com/akkurse/akurse-port/releases"><img src="https://img.shields.io/github/v/release/akkurse/akurse-port?style=flat-square&color=3f3f46" alt="Latest Release"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64-27272a.svg?style=flat-square" alt="Windows x64">
</p>

---

> **Disclaimer**
>
> **Important:** This repository and its release archives contain **no original game files, game code, game assets, encryption keys, saves, caches, screenshots, or proprietary third-party SDK binaries**. You must supply your own copy of the supported title. This project is independent and is not affiliated with, endorsed by, or connected to any game developer, publisher, or hardware vendor. Do **not** post links to game downloads/dumps or upload copyrighted media, keys, or proprietary DLLs in issues or pull requests — such content will be removed immediately. Replacement shaders are written or adapted from the layer's own translation output; see [shaders/replace/README.md](shaders/replace/README.md).

## What's inside

- **Minimalist AKURSE launcher** — clean, flat monochrome graphite interface with a custom geometric icon, 7 switchable color themes (plus Palette Studio), 14 launcher languages, and a matching in-game overlay palette.
- **Non-RT / GTX 16-series graphics & lighting** — lightweight software ray-tracing mode, interior ambient lighting with configurable probe-grid quality, exterior sky-probe fill, anti-blotch and shadow-flicker fixes, opt-in adaptive/foveated VRS, and neutral stub options for GPUs without hardware RT cores.
- **6 GB VRAM stability** — proactive near-band texture thinning inside the VRAM margin, small-category retention (so characters keep detail when memory is tight), pressure-gated shadow L0 upload demotion, and slot-reusing 4 MiB copy slabs.
- **CPU & frame-prep overhead reductions** — built on the upstream **VODKA `v0.8.1`** runtime with parallelized subrender lighting/post splits, asynchronous queue submission offload, opt-in async present queue, translucent **F9/F10** overlays, scoped and coalesced barriers, per-thread affine allocator pools, striped page-watch tracking, indexed pending promotion, persistent DirectStorage decode caching, and a D3D12 background-processing disable toggle on gameplay devices.
- **Vendor-free 2×–6× MVFG & adaptive pacing** — built-in motion-vector frame generation (`MVFG`, no vendor runtime required) alongside DLSS, FSR, and XeSS, plus opt-in `LARP_FG_ADAPT=1` pause/resume by base rate and monitor refresh.
- **CPU, storage & stability guards** — default-off DirectStorage plain-ZLIB disk cache, transient save-commit lock retry, cached XMA band tables, Windows Sticky Keys guard, safe restart after device loss (`LARP_SAFE_AFTER_LOSS`), and default-on loader/title-code stability guards (`crashguard`, `joinwake`, `jobcontexts`, `cullarea`, `phase_queue`).
- **Native HUD & menu scaling fix** — avoids forcing 1080p UI scaling under the 6 GB VRAM guard (`LARP_VRAM_ZONES=1`, `LARP_UI_1080P` unset) so menus and pause screens remain crisp and properly sized.
- **Isolated, SHA-256-verified updates** — checks only this repository's GitHub Releases (no external upstream mirror fallback) and verifies every download against `SHA256SUMS.txt` and matching launcher/runtime build stamps before installing.

## Requirements

- **OS:** Windows 10 or Windows 11 (64-bit) with [Microsoft Edge WebView2 Evergreen Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/) (for the GUI launcher; the runtime CLI works without it).
- **CPU:** x86-64-v3 processor with AVX2 (6+ cores recommended).
- **RAM:** 16 GB or more (keep Windows pagefile system-managed or large enough with at least 20 GB free on the cache drive).
- **GPU:** Direct3D 12 GPU and current driver supporting Enhanced Barriers, Shader Model 6.6, Resource Binding Tier 3, and 32-lane waves.
  - Tuned specifically for **NVIDIA GeForce GTX 16-series** (e.g. GTX 1660 SUPER 6 GB).
  - NVIDIA RTX GPUs also work (disable software RT overrides under **Settings → AKURSE (GTX 16)** to use hardware ray tracing).
  - AMD Radeon RDNA 2+ support is experimental (start with FSR).
- **Runtimes:** Microsoft Direct3D 12 Agility SDK 1.620.2 (and optional FSR / DLSS / XeSS / Streamline / SDL3 libraries), downloaded on demand with pinned SHA-256 verification inside the launcher under **System → Runtimes** or via `scripts\get-runtimes.ps1`.

## Quick start

1. Download `akurse-win64.zip` and `SHA256SUMS.txt` from the [Releases](https://github.com/akkurse/akurse-port/releases) page.
2. Verify the archive checksum in PowerShell before extracting:
   ```powershell
   Get-FileHash -Algorithm SHA256 .\akurse-win64.zip
   Get-Content .\SHA256SUMS.txt
   ```
   Confirm both 64-character hashes match identically.
3. Extract the **entire** archive (including `shader-replace\`) into a new writable folder outside your game directory and outside any source checkout.
4. *(Optional)* To keep launcher configuration beside the executables, create an empty file named `akurse-portable.txt` next to `akurse-launcher.exe` before first launch.
5. Run **`akurse-launcher.exe`** (it pairs with the bundled upstream-compatible `vodka.exe` runtime engine):
   - Select your game folder when prompted.
   - Open **System → Runtimes** and install the recommended components (at minimum Direct3D 12 Agility SDK, plus FSR if using a GTX card).
   - Adjust presets on **Play** and optionally run **Prepare shaders** once before your first session.
   - Open **Settings → Game & Launcher → Launcher Language** to switch languages at any time.

> **Upgrading from an existing install:** Your saves, settings, and shader cache live in your configured data/cache folders and stay untouched. Upgrading from `v1.2.0` requires **0 shader rebuilds** — all new `v1.3.0` switches are runtime-only. Upgrading from `v1.1.0` (`v0.7.7`) keeps ~99% of NVIDIA shader translations and cached driver blobs warm.

## Build from source

Prerequisites:

- Rust toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml) (via `rustup`)
- Visual Studio Build Tools (C++ x64 workload) and Windows SDK (including x64 `dxc.exe`, or set `DXC`)
- Node.js 24+ and `pnpm` (or `corepack`)

Run checks (no game files required):

```powershell
.\scripts\check.ps1                   # Runtime and launcher
.\scripts\check.ps1 -Scope Runtime    # Runtime only
.\scripts\check.ps1 -Scope Launcher   # Launcher only
.\scripts\tests\build-release.ps1     # Packaging test fixtures
```

Build a clean portable release ZIP and `SHA256SUMS.txt` into `dist\`:

```powershell
.\scripts\build-release.ps1 -SkipInstaller
```

Use `-TargetDir <path>` for a dedicated Cargo output folder, or `-AllowDirty` for local uncommitted test builds.

---

## Русский (краткое описание)

**AKURSE** — самостоятельная сборка открытого слоя совместимости для Windows x64, настроенная под видеокарты **с 6 ГБ видеопамяти без аппаратной трассировки лучей** (например, NVIDIA GeForce GTX 1660 SUPER), с минималистичным серым лаунчером.

> **Важно:** В этом репозитории и в архивах релизов **нет оригинальных файлов игры, кода игры, текстур, ключей, сохранений, кэша, скриншотов или проприетарных DLL**. Вы используете собственную копию игры. Проект независим и не связан с разработчиками или издателями игры.

### Быстрый старт

1. Скачайте `akurse-win64.zip` и `SHA256SUMS.txt` со страницы [релизов](https://github.com/akkurse/akurse-port/releases).
2. Сверьте контрольную сумму архива в PowerShell:
   ```powershell
   Get-FileHash -Algorithm SHA256 .\akurse-win64.zip
   Get-Content .\SHA256SUMS.txt
   ```
3. Распакуйте **весь** архив (включая папку `shader-replace`) в отдельную пустую папку — не внутрь папки с игрой.
4. *(По желанию)* Чтобы хранить настройки лаунчера рядом с программой, создайте пустой файл `akurse-portable.txt` рядом с `akurse-launcher.exe`.
5. Запустите **`akurse-launcher.exe`**, укажите папку с игрой, установите нужные компоненты во вкладке **Система → Компоненты** (минимум Direct3D 12; для карт GTX также рекомендуется FSR) и нажмите **Играть**.

---

## Security

Only download builds from [this repository's official Releases page](https://github.com/akkurse/akurse-port/releases) and always verify `SHA256SUMS.txt`. See [SECURITY.md](SECURITY.md) for reporting vulnerabilities.

## License & credits

AKURSE is licensed under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE). Complete corresponding source code (including build scripts, launcher, and replacement shader sources) is provided alongside every release in accordance with GPLv3 Section 6. Third-party libraries retain their respective licenses.

For full upstream attribution (including **VODKA**, **AURA**, **LarpCity**, **VIctory**, **Darner**, and all contributing developers), see [CREDITS.md](CREDITS.md).
