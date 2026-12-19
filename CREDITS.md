# Credits & Attribution

**AKURSE** is an independent derivative work licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)). It builds directly on the open-source work of many upstream authors and communities listed below.

## Direct upstream bases

- **VODKA** (`v0.8.1` baseline, commit `da4549a7`, and ported upstream PRs), by **skuza** and contributors — GPL-3.0-or-later.
- **AURA** (GTX 16xx / DXR 1.0 software ray-tracing, interior ambient lighting, and 6 GB VRAM workarounds), by **nogueiraaaabb** and contributors — GPL-3.0-or-later.
- **LarpCity** (`git.larpcity.xyz/larpcity/larp`) and its contributors — GPL-3.0-or-later.
- **VIctory**, by **Marvisak** and contributors — the original Xbox Series compatibility layer (GPL-3.0-or-later).

## Upstream projects & contributors (via VODKA / AURA)

- **XCL**, by **ivall** and contributors — title behavior reference used when writing upstream fixes.
- **Darner**, by **TrustNo1** and contributors (GPL-3.0-or-later) — mouse & keyboard bindings, 1:1 mouse look, map/menu hooks, and post-processing shader strips (originally adapted from VIda and ZiZc3's VI-Patch).
- **Community Enhanced larp** (`gamingwithhomie/larp`) and **larp (CNF build)** contributors — stability, save recovery, BC7 dictionary decoding, sync/readback, and screen-effect toggles.
- **Tequila** (`recompdev/tequila`), GPL — scheduling, pipeline retention, and long-frame diagnostics.
- **VI-Ultrawide** (`outcome/VI-Ultrawide`, v0.1.9), by **outcome** — ultrawide and arbitrary-resolution HUD scaling (bundled in `crates/larp-ultrawide`; see `crates/larp-ultrawide/CREDITS.txt`).
- **OceanDrive**, by **SpaYco** and contributors (GPL-3.0) — async PSO compilation, stall diagnostics, Series S native TAAU fallback, and NVIDIA shader-heap profile setup.
- **GIMZZY** (`GimzzyLarpSrcV3.0.0`, GPL-3.0-or-later) — audio crackling fixes, RAM/VRAM leak and settle-hitch fixes, DXCache trimming, GPU overlap improvements, and shader lowering passes.
- **DropItLikeItsHot**, **MiniXS**, and **Boxon** (GPL-3.0-or-later) — filled-levels flag, descriptor fixes, striped address watch, and worker scheduling.
- **Whiskey**, by **frizzynero** (`nerofrizzy`) — shader cache write fallback and opt-in sun-shadow tile packing.
- **vodka-fw**, by **tomk134** (GPL-3.0-or-later) — camera prediction and mirrored-margin concepts for Frame Warp (see `docs/frame-warp.md`).
- **vodka-gtx1660**, by **susanya27** — GTX 1660 inline recording buffer sizing inspiration.
- **Clancy**, by **ka1qux** — shared shader translation manifest framework and BLAS compaction (via VODKA `v0.7.7+`).
- **larp-more-better** (`EmanuelErnesto`) and **PengVIn** (`joshdude`) — direct mip reads and sharded texture-layout caching (via VODKA `v0.8.0+`, GPL-3.0-or-later).
- Individual upstream contributors credited in VODKA / AURA history: **KevinVenancio**, **oVolkra**, **wh0am-i**, **borxR**, **YCX81**, **CreativeNa**, **VGLALALA**, **geektechniquestudios**, **rinsrevenge**, **pLexiiCoGrapher**, **KurepaBoss**, **awages2017**, **brutalizer69**, **fantastic-candy**, **hodenbaer**, **PappyVanPoodle**, and everyone who filed bug reports, traces, and patches.

## Optional on-demand runtimes (not bundled)

Downloaded only on user request with pinned SHA-256 verification and accompanying upstream license files:

- **Microsoft Direct3D 12 Agility SDK** (Microsoft license)
- **AMD FidelityFX SDK / FSR** (MIT license)
- **Intel XeSS** (Intel license)
- **NVIDIA DLSS / Streamline** (NVIDIA license)
- **Universal MFG-Unlocker** (`dashdogy/MFG-Unlocker`)
- **SDL3** (zlib license)

## Bundled third-party components

- **AMD Direct3D 12 Memory Allocator (D3D12MA)** — see `crates/larp-gpu/d3d12ma/LICENSE.txt` and `NOTICES.txt`.
- **libdeflate 1.27** — see `third-party/libdeflate-1.27/COPYING`.
- **Opus 1.5.2** — see `third-party/opus-1.5.2/COPYING`.
- **Archivo** variable font — SIL Open Font License 1.1 (`launcher/src/fonts/`).
- **Tauri 2**, **Rust**, **Vite**, and their crate/npm dependencies as pinned in `Cargo.lock`, `launcher/src-tauri/Cargo.lock`, and `launcher/pnpm-lock.yaml`.
