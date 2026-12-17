// Ported from Larp-Fall v3.0.0 (Fall3D2/Larp-Fall, GPL-3.0), crates/larp-gpu/src/ambient_rdna1.rs,
// itself adapted from Victory's ambient.rs. Used here for GTX 16xx (DXR tier 1.0) with LARP_SOFT_RT.
// The C++ helpers (cpp/src/d3d12_ambient_gi.cpp) are rewritten in Rust below (`pack_constants`, `dispatch_dims`).
//! Dynamic indirect diffuse light + depth crease AO + indoor volumetric air
//! clamp + missed reflection sky-probe clamp for pre-RDNA 2 GPUs without
//! hardware ray tracing (AMD RDNA 1 / RX 5700 XT, Vega, Polaris).
//!
//! Merges Victory-Dub (`ambient.rs`) breakthroughs with Larp-Fall RDNA 1 tuning:
//! - After `CS_CacheScreenSpaceRadiance`: soft-Reinhard compresses visible
//!   radiance into a 64x36 grid (`keep`) and tracks a clock-settled moving
//!   average (`mean`, parallel 64-lane `groupshared` reduction with instant
//!   `3.0x` scene-jump snap when walking into/out of interiors).
//! - After `CS_ScreenProbes_TemporalResolve`: computes directional first-order
//!   harmonics at 160x90 points using an LDS `groupshared` tiled `gather`
//!   (64x fewer global VRAM reads on RDNA 1), caps distant sky weight so windows
//!   never flood rooms, scrubs RT-off probe garbage (`is_probe_garbage`), and
//!   applies fast 8-sample `sincos`/`rsqrt` depth crease AO with silhouette
//!   `depth_jump` rejection (eliminating black speckled trails behind vehicles).
//! - After `CS_AccumulateLocalLightInscatteringVolume`: bounds indoor air
//!   inscattering (`clear_air`, `LARP_RDNA1_AMBIENT_AIR`, default `1.5`) and
//!   scrubs volumetric probe garbage.
//! - After indirect `CS_RayMiss_de6b91a6`: caps missed reflection sky-probe
//!   radiance (`cap_reflect`, `LARP_RDNA1_AMBIENT_REFLECT`, default `1.5`) and
//!   scrubs neon/NaN sparkles so glossy wooden floors & kitchen cabinets indoors
//!   never blow out to blinding white.
//!
//! Environment variables:
//! - `LARP_RDNA1_AMBIENT`: `0`/`off` (disabled), `<float>` (dynamic GI share,
//!   e.g. `0.85`), or `constant:<float>` (constant floor + depth crease AO).
//! - `LARP_RDNA1_AMBIENT_AIR`: `<float>` multiple of room light for indoor
//!   volumetric air clamp (default `1.5`, `0` disables).
//! - `LARP_RDNA1_AMBIENT_REFLECT`: `<float>` multiple of surrounding light for
//!   missed reflection rays (default `1.5`, `0` disables).
//! - `LARP_RDNA1_AMBIENT_MOST`: `<float>` upper cap on the title's own diffuse
//!   resolve light as a multiple of the GI estimate (default `1.0`, `>= 0.0`;
//!   `0` uses the pure estimate).
//! - `LARP_RDNA1_AMBIENT_SHADE`: `<strength>,<radius_m>` for depth crease AO
//!   (default `1.0,0.6`).
//! - `LARP_RDNA1_AMBIENT_QUALITY`: `fast` (default, 32x18 cells / 80x45 probes /
//!   3x3 keep / 4-tap AO), `balanced` (48x28 / 112x64 / 3x3 / 4), or `high`
//!   (original 64x36 / 160x90 / 5x5 / 8).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{Host, HostList, host};

/// Programs of the title that this stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light of screen probes (`CS_ScreenProbes_TemporalResolve*`).
    /// `cb` marks checkerboard `_CB` variants whose packed diffuse UAV sits at [`LIGHT_CB`].
    Resolve { cb: bool },
    /// Caches visible surface radiance (`CS_CacheScreenSpaceRadiance`).
    Radiance,
    /// Accumulates local light inscattering into the volumetric air grid.
    Air,
    /// Gives missed reflection rays the sky probe's light (`CS_RayMiss_de6b91a6`,
    /// dispatched indirectly). Without RT, every reflection misses and paints
    /// indoor glossy wood/cabinets blinding white unless capped here.
    Reflect,
    /// Filters the light transparent surfaces and particles take from their
    /// 32x16x64 volume (`CS_SpatialFilterAlpha`). Without RT it holds the sky's
    /// light indoors too: dust, smoke and glass turn into white specks and a
    /// pale haze. Bounded like the air (`LARP_RDNA1_AMBIENT_ALPHA`). The idea is
    /// from `Androtim/MiniXS` (`ambient.rs`, itself from `lobomfz/VIctory-xmem`
    /// PR #186, GPL-3.0); here it reuses the air's bound instead of a pass of its own.
    Alpha,
}

/// Identifies the shader role from its container bytes (if ambient stand-in is active).
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    if !on() {
        return None;
    }
    role_of(container)
}

fn role_of(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve_CB") {
        Some(Role::Resolve { cb: true })
    } else if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve { cb: false })
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if has(b"CS_RayMiss_de6b91a6") {
        Some(Role::Reflect)
    } else {
        None
    }
}

/// Root parameter slot and table offset (in dwords) for each texture.
pub(crate) const LIGHT: (usize, u64) = (1, 176);
/// Diffuse GI UAV output of checkerboard `CS_ScreenProbes_TemporalResolve_CB` variants.
pub(crate) const LIGHT_CB: (usize, u64) = (1, 184);
/// Scene depth SRV (`R32_FLOAT` / depth plane) in `CS_ScreenProbes_TemporalResolve*`.
pub(crate) const DEPTH: (usize, u64) = (0, 688);
/// Legacy depth slot checked only when `(0, 688)` is absent and `(0, 464)` is not stencil.
pub(crate) const DEPTH_LEGACY: (usize, u64) = (0, 464);
/// Scene stencil SRV (`X32_TYPELESS_G8X24_UINT` / `X24_TYPELESS_G8_UINT`, bit 3 = interior).
pub(crate) const STENCIL: (usize, u64) = (0, 464);
pub(crate) const RADIANCE: (usize, u64) = (1, 16);
pub(crate) const AIR: (usize, u64) = (1, 32);
pub(crate) const REFLECT: (usize, u64) = (1, 104);
/// Sky probe cube SRV (`R9G9B9E5_SHAREDEXP`, 6 slices) in `CS_RayMiss`.
pub(crate) const SKY_PROBE: (usize, u64) = (0, 832);
/// Where `CS_SpatialFilterAlpha` writes its volume (R11G11B10_FLOAT, 32x16x64).
pub(crate) const ALPHA: (usize, u64) = (1, 24);

fn srv_to_words(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> [u32; 10] {
    let mut words = [0u32; 10];
    let n = std::mem::size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>().min(40);
    // SAFETY: plain D3D12 POD descriptor copied into ten dwords.
    unsafe { std::ptr::copy_nonoverlapping(std::ptr::from_ref(desc).cast::<u8>(), words.as_mut_ptr().cast::<u8>(), n) };
    words
}

/// Whether a title SRV description targets a stencil plane rather than depth.
/// Note: in `D3D12_SHADER_RESOURCE_VIEW_DESC`, `Anonymous` is 8-byte aligned
/// (4-byte pad at word 3), so `Texture2D.MipLevels` is word 5 and `PlaneSlice`
/// is word 6.
pub(crate) fn is_stencil_srv_desc(words: &[u32; 10]) -> bool {
    if matches!(crate::resource::pc_format(words[0]), 22 | 47) {
        return true;
    }
    // SAFETY: 40-byte POD buffer laid out as `D3D12_SHADER_RESOURCE_VIEW_DESC`.
    let desc = unsafe { std::ptr::from_ref(words).cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>().read_unaligned() };
    if desc.ViewDimension == D3D12_SRV_DIMENSION_TEXTURE2D {
        // SAFETY: `ViewDimension` checked as `TEXTURE2D`.
        return unsafe { desc.Anonymous.Texture2D.PlaneSlice == 1 };
    }
    false
}

/// Synthesizes a single-mip plane-0 depth SRV for a depth/depth-stencil resource format.
pub(crate) fn depth_srv_words(res_fmt: i32) -> Option<[u32; 10]> {
    let view_fmt = match res_fmt {
        19 | 20 => 21,      // R32G8X24_TYPELESS / D32_FLOAT_S8X24_UINT -> R32_FLOAT_X8X24_TYPELESS
        44 | 45 => 46,      // R24G8_TYPELESS / D24_UNORM_S8_UINT -> R24_UNORM_X8_TYPELESS
        39 | 40 | 41 => 41, // R32_TYPELESS / D32_FLOAT / R32_FLOAT -> R32_FLOAT
        53 | 55 | 56 => 56, // R16_TYPELESS / D16_UNORM / R16_UNORM -> R16_UNORM
        _ => return None,
    };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(view_fmt),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
    };
    Some(srv_to_words(&desc))
}

/// Synthesizes a single-mip plane-1 uint2 stencil SRV for a dual-plane depth-stencil format.
pub(crate) fn stencil_srv_words(res_fmt: i32) -> Option<[u32; 10]> {
    let view_fmt = match res_fmt {
        19 | 20 => 22, // X32_TYPELESS_G8X24_UINT
        44 | 45 => 47, // X24_TYPELESS_G8_UINT
        _ => return None,
    };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(view_fmt),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 1, ResourceMinLODClamp: 0.0 },
        },
    };
    Some(srv_to_words(&desc))
}

/// Synthesizes a single-mip `TextureCube` SRV for an `R9G9B9E5_SHAREDEXP` (67) sky probe.
pub(crate) fn cube_srv_words(res_fmt: i32) -> [u32; 10] {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(res_fmt),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            TextureCube: D3D12_TEXCUBE_SRV { MostDetailedMip: 0, MipLevels: 1, ResourceMinLODClamp: 0.0 },
        },
    };
    srv_to_words(&desc)
}

/// Whether a texture resource format can back a float depth SRV.
pub(crate) fn is_depth_resource_format(fmt: i32) -> bool {
    matches!(fmt, 19 | 20 | 21 | 39 | 40 | 41 | 44 | 45 | 46 | 53 | 55 | 56)
}

/// Whether a texture resource format can back a dual-plane uint2 stencil SRV (`.g`).
pub(crate) fn is_stencil_resource_format(fmt: i32) -> bool {
    matches!(fmt, 19 | 20 | 21 | 22 | 44 | 45 | 46 | 47)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    if set.is_empty() || set.eq_ignore_ascii_case("off") || set == "0" {
        return Set::Off;
    }
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("LARP_RDNA1_AMBIENT").unwrap_or_default()))
}

/// Whether the RDNA 1 ambient stand-in is enabled.
pub(crate) fn on() -> bool {
    set() != Set::Off
}

/// Indoor air inscattering cap as a multiple of surrounding room light.
/// Defaults to `1.5` when dynamic GI is active; set `LARP_RDNA1_AMBIENT_AIR=0` to disable.
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LARP_RDNA1_AMBIENT_AIR") {
        Ok(raw) => raw.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(1.5),
        Err(_) => 1.5,
    })
}

/// Transparent surfaces' and particles' light cap as a multiple of room light
/// (`LARP_RDNA1_AMBIENT_ALPHA`, `1.0` when unset). Always on, at most `1.0`: without it
/// the volume holds the sky's light indoors and smoke, steam and gunfire glow white and
/// cyan in every room. A `0` (the v1.1.0 launcher's) or a larger value is taken as `1.0`.
fn alpha() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let asked = std::env::var("LARP_RDNA1_AMBIENT_ALPHA").ok().and_then(|raw| raw.trim().parse::<f32>().ok());
        asked.filter(|v| v.is_finite() && *v > 0.0).map_or(1.0, |v| v.min(1.0))
    })
}

/// Missed reflection sky-probe cap as a multiple of surrounding pixel light.
/// Defaults to `1.5` when dynamic GI is active; set `LARP_RDNA1_AMBIENT_REFLECT=0` to disable.
fn reflect() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LARP_RDNA1_AMBIENT_REFLECT") {
        Ok(raw) => raw.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(1.5),
        Err(_) => 1.5,
    })
}

fn parse_most(raw: Option<&str>) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(1.0)
}

/// Upper cap on the title's own diffuse resolve light (`Role::Resolve`) as a
/// multiple of the estimated indirect light (`LARP_RDNA1_AMBIENT_MOST`,
/// default `1.0`). Under `LARP_SOFT_RT_MISS`, the title leaves unoccluded sky
/// light on figures only; a `4.0` cap lets a character near the eye dominate
/// its own probe neighbourhood so the estimate rises with it until it glows
/// (AURA v1.1.1 `c62a294`). Set `0` for the pure estimate.
fn most() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| parse_most(std::env::var("LARP_RDNA1_AMBIENT_MOST").ok().as_deref()))
}

fn parse_sky(raw: Option<&str>) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.35)
}

/// Exterior shaded diffuse sky-probe floor scale (`LARP_RDNA1_AMBIENT_SKY`,
/// default `0.35`, `0` disables). Multiplies the smoothed pre-exposed sky probe
/// cubemap mean (`SKY_PROBE`) on pixels where the scene stencil interior bit is
/// clear so shaded terrain/walls stay matched to sky-lit dynamic characters.
fn sky() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| parse_sky(std::env::var("LARP_RDNA1_AMBIENT_SKY").ok().as_deref()))
}

fn parse_bool(raw: Option<&str>) -> bool {
    matches!(raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("1" | "on" | "true" | "yes"))
}

fn parse_scale(raw: Option<&str>) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or(1.0, |v| v.min(4.0))
}

/// Whether the opt-in v2 hemisphere GI + dual-radius IGN AO + FP16/LDS path is
/// requested (`LARP_AMBIENT_V2`, default off for `8b86e61` compatibility).
pub(crate) fn v2() -> bool {
    static SET: OnceLock<bool> = OnceLock::new();
    *SET.get_or_init(|| parse_bool(std::env::var("LARP_AMBIENT_V2").ok().as_deref()))
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct V2Params {
    shade_lift: f32,
    ao: f32,
    bounce: f32,
    hemi: f32,
}

fn v2_params() -> V2Params {
    static SET: OnceLock<V2Params> = OnceLock::new();
    *SET.get_or_init(|| V2Params {
        shade_lift: parse_scale(std::env::var("LARP_AMBIENT_SHADE_LIFT").ok().as_deref()),
        ao: parse_scale(std::env::var("LARP_AMBIENT_AO").ok().as_deref()),
        bounce: parse_scale(std::env::var("LARP_AMBIENT_BOUNCE").ok().as_deref()),
        hemi: parse_scale(std::env::var("LARP_AMBIENT_HEMI").ok().as_deref()),
    })
}

/// Whether `Role::Reflect` will sample the sky probe on the current frame.
pub(crate) fn wants_sky_probe() -> bool {
    if !matches!(set(), Set::Estimate(_)) || sky() <= 0.0 {
        return false;
    }
    if !SKY_SAMPLED.load(Ordering::Acquire) {
        return true;
    }
    let frame = crate::frame::current();
    let refresh = should_refresh(KEPT.load(Ordering::Acquire), GATHERED.load(Ordering::Acquire), frame);
    refresh && LAST_SKY_FRAME.load(Ordering::Relaxed) != frame
}

/// Clock-based settling so lighting adapts smoothly regardless of FPS
/// (750 ms tau, rate-limited in log-luminance space without instant snaps).
fn frame_ms(role: Role) -> f32 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    static DT: AtomicU32 = AtomicU32::new(0x4204_0000); // 33.0 ms
    if role != Role::Radiance {
        return f32::from_bits(DT.load(Ordering::Relaxed));
    }
    let now = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let last = LAST.swap(now, Ordering::Relaxed);
    let dt = match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    };
    DT.store(dt.to_bits(), Ordering::Relaxed);
    dt
}

/// Strength and radius (in metres) of depth-based crease AO.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut s = [1.0f32, 0.6f32];
        if let Ok(raw) = std::env::var("LARP_RDNA1_AMBIENT_SHADE") {
            for (to, v) in s.iter_mut().zip(raw.split(',')) {
                if let Ok(parsed) = v.trim().parse::<f32>()
                    && parsed.is_finite()
                    && parsed >= 0.0
                {
                    *to = parsed;
                }
            }
        }
        s
    })
}

/// Quality preset (`LARP_RDNA1_AMBIENT_QUALITY`, default `fast`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Quality {
    Fast,
    Balanced,
    High,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Grid {
    cx: u32,
    cy: u32,
    px: u32,
    py: u32,
}

impl Grid {
    const fn cells(self) -> u64 {
        self.cx as u64 * self.cy as u64
    }
    const fn points(self) -> u64 {
        self.px as u64 * self.py as u64
    }
    const fn cell_bytes(self) -> u64 {
        self.cell_bytes_for(false)
    }
    const fn cell_bytes_for(self, v2: bool) -> u64 {
        // `[0..CELLS)` radiance, `[CELLS]` room mean, `[CELLS+1..2*CELLS]` positions,
        // `[2*CELLS+1]` (`EXT_IDX`) smoothed exterior luminance,
        // `[2*CELLS+2]` (`SKY_IDX`) smoothed pre-exposed sky probe cubemap mean.
        // v2 adds 5 extra float4 slots (+80 B): `SKY_TOP_IDX`, `SKY_BOT_IDX`,
        // `HEMI_TOP_IDX`, `HEMI_BOT_IDX`, `BOUNCE_DIR_IDX`.
        let tail = if v2 { 8 } else { 3 };
        (2 * self.cells() + tail) * 16
    }
    const fn point_bytes(self) -> u64 {
        // 3 directional SH float4s + 1 compact float4(light.rgb, linear_z) per probe.
        self.points() * 4 * 16
    }
    const fn cell_dispatch(self) -> (u32, u32, u32) {
        (self.cx.div_ceil(8), self.cy.div_ceil(4), 1)
    }
    const fn probe_dispatch(self) -> (u32, u32, u32) {
        (self.px.div_ceil(8), self.py.div_ceil(8), 1)
    }
}

fn parse_quality(raw: Option<&str>) -> Quality {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("balanced" | "medium" | "med") => Quality::Balanced,
        Some("high" | "ultra" | "full") => Quality::High,
        _ => Quality::Fast,
    }
}

fn quality() -> Quality {
    static SET: OnceLock<Quality> = OnceLock::new();
    *SET.get_or_init(|| parse_quality(std::env::var("LARP_RDNA1_AMBIENT_QUALITY").ok().as_deref()))
}

impl Quality {
    const fn grid(self) -> Grid {
        match self {
            Quality::Fast => Grid { cx: 32, cy: 18, px: 80, py: 45 },
            Quality::Balanced => Grid { cx: 48, cy: 28, px: 112, py: 64 },
            Quality::High => Grid { cx: 64, cy: 36, px: 160, py: 90 },
        }
    }

    const fn bytecode(self) -> StageBytecode {
        self.bytecode_for(false)
    }

    const fn bytecode_for(self, v2: bool) -> StageBytecode {
        macro_rules! bundle {
            ($tag:literal, $preset:literal) => {
                StageBytecode {
                    keep: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_keep.dxil")),
                    mean: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_mean.dxil")),
                    place: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_place.dxil")),
                    gather: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_gather.dxil")),
                    tally_ext: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_tally_ext.dxil")),
                    raise: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_raise.dxil")),
                    raise_st: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_raise_st.dxil")),
                    air: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_air.dxil")),
                    reflect: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_reflect.dxil")),
                    sample_sky: include_bytes!(concat!(env!("OUT_DIR"), "/", $tag, "_", $preset, "_sample_sky.dxil")),
                }
            };
        }
        match (v2, self) {
            (false, Quality::Fast) => bundle!("ambient", "fast"),
            (false, Quality::Balanced) => bundle!("ambient", "balanced"),
            (false, Quality::High) => bundle!("ambient", "high"),
            (true, Quality::Fast) => bundle!("ambient_v2", "fast"),
            (true, Quality::Balanced) => bundle!("ambient_v2", "balanced"),
            (true, Quality::High) => bundle!("ambient_v2", "high"),
        }
    }
}

struct StageBytecode {
    keep: &'static [u8],
    mean: &'static [u8],
    place: &'static [u8],
    gather: &'static [u8],
    tally_ext: &'static [u8],
    raise: &'static [u8],
    raise_st: &'static [u8],
    air: &'static [u8],
    reflect: &'static [u8],
    sample_sky: &'static [u8],
}

struct Pass {
    grid: Grid,
    quality: Quality,
    v2: bool,
    root: ID3D12RootSignature,
    root_st: ID3D12RootSignature,
    root_sky: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    tally_ext: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    raise_st: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    sample_sky: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}

// SAFETY: D3D12 pipeline states, root signatures, and default-heap resources are thread-safe.
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

fn device_supports_v2(device: &ID3D12Device) -> bool {
    let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    let mut o4 = D3D12_FEATURE_DATA_D3D12_OPTIONS4::default();
    // SAFETY: queries plain POD D3D12 feature structs of their exact sizes.
    let ok1 = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
    };
    let ok4 = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS4, (&raw mut o4).cast(), size_of_val(&o4) as u32)
    };
    ok1.is_ok()
        && ok4.is_ok()
        && o1.WaveOps.as_bool()
        && o1.WaveLaneCountMin <= 32
        && o1.WaveLaneCountMax >= 32
        && o4.Native16BitShaderOpsSupported.as_bool()
}

fn make() -> windows::core::Result<Pass> {
    let h = host().ok_or_else(windows::core::Error::empty)?;
    let q = quality();
    if v2() {
        if device_supports_v2(&h.device) {
            match make_with(h, q, true) {
                Ok(pass) => return Ok(pass),
                Err(error) => {
                    tracing::warn!(%error, "RDNA1 ambient: v2 pipeline creation failed, falling back to v1");
                }
            }
        } else {
            tracing::warn!("RDNA1 ambient: device lacks Wave32 or native 16-bit shader ops, falling back to v1");
        }
    }
    make_with(h, q, false)
}

fn make_with(h: &Host, q: Quality, use_v2: bool) -> windows::core::Result<Pass> {
    let device = &h.device;
    let grid = q.grid();
    let bc = q.bytecode_for(use_v2);
    // SAFETY: root signatures are embedded in the DXC-compiled shader blobs.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bc.keep)? };
    let root_st: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bc.tally_ext)? };
    let root_sky: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bc.sample_sky)? };
    let pipeline = |rs: &ID3D12RootSignature, code: &[u8]| -> windows::core::Result<ID3D12PipelineState> {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(rs.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        // SAFETY: `desc` holds a valid root signature clone and static DXIL bytecode.
        let made = unsafe { device.CreateComputePipelineState(&desc) };
        drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
        made
    };
    let keep = pipeline(&root, bc.keep)?;
    let mean = pipeline(&root, bc.mean)?;
    let place = pipeline(&root, bc.place)?;
    let gather = pipeline(&root, bc.gather)?;
    let tally_ext = pipeline(&root_st, bc.tally_ext)?;
    let raise = pipeline(&root, bc.raise)?;
    let raise_st = pipeline(&root_st, bc.raise_st)?;
    let air = pipeline(&root, bc.air)?;
    let reflect = pipeline(&root, bc.reflect)?;
    let sample_sky = pipeline(&root_sky, bc.sample_sky)?;
    let cells = h.uav_buffer(crate::hostmem::Pool::Copies, grid.cell_bytes_for(use_v2)).ok_or_else(windows::core::Error::empty)?;
    let points = h.uav_buffer(crate::hostmem::Pool::Copies, grid.point_bytes()).ok_or_else(windows::core::Error::empty)?;
    Ok(Pass {
        grid,
        quality: q,
        v2: use_v2,
        root,
        root_st,
        root_sky,
        keep,
        mean,
        place,
        gather,
        tally_ext,
        raise,
        raise_st,
        air,
        reflect,
        sample_sky,
        cells,
        points,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        make()
            .inspect_err(|error| tracing::warn!(%error, "RDNA1 ambient: dynamic GI passes unavailable"))
            .ok()
    })
    .as_ref()
}


/// Rust port of Larp-Fall's `larp_cpp_ambient_pack_constants`.
#[allow(clippy::too_many_arguments)]
fn pack_constants(
    role: Role,
    level: f32,
    constant: f32,
    shade_strength: f32,
    shade_radius: f32,
    width: u32,
    height: u32,
    dt_ms: f32,
    air_mult: f32,
    reflect_mult: f32,
    resolve_most: f32,
) -> [u32; 14] {
    let safe_dt = if dt_ms > 0.0 && dt_ms.is_finite() { dt_ms } else { 33.0 };
    let follow = if role == Role::Radiance { 1.0 - (-safe_dt / 750.0).exp() } else { 0.04 };
    let most = if role == Role::Reflect { reflect_mult } else { resolve_most };
    [
        level.to_bits(),
        constant.to_bits(),
        shade_strength.to_bits(),
        shade_radius.to_bits(),
        0.1f32.to_bits(),
        0.45f32.to_bits(),
        width,
        height,
        follow.to_bits(),
        most.to_bits(),
        air_mult.to_bits(),
        0.0f32.to_bits(),
        0.5f32.to_bits(),
        (safe_dt / 1000.0).to_bits(),
    ]
}

fn pack_constants_v2(base: [u32; 14], params: V2Params, frame: u64) -> [u32; 20] {
    let mut out = [0u32; 20];
    out[..14].copy_from_slice(&base);
    out[14] = params.shade_lift.to_bits();
    out[15] = params.ao.to_bits();
    out[16] = params.bounce.to_bits();
    out[17] = params.hemi.to_bits();
    out[18] = (frame & 0xFFFF) as u32;
    out[19] = 0;
    out
}

fn dispatch_dims(role: Role, grid: Grid, width: u32, height: u32, slices: u32) -> (u32, u32, u32) {
    match role {
        Role::Radiance => grid.cell_dispatch(),
        Role::Air | Role::Alpha => (width.div_ceil(8), height.div_ceil(8), slices.div_ceil(2)),
        Role::Reflect | Role::Resolve { .. } => (width.div_ceil(8), height.div_ceil(8), 1),
    }
}

fn dispatch_dims_for(role: Role, grid: Grid, use_v2: bool, width: u32, height: u32, slices: u32) -> (u32, u32, u32) {
    if use_v2 && matches!(role, Role::Resolve { .. }) {
        return (width.div_ceil(16), height.div_ceil(16), 1);
    }
    dispatch_dims(role, grid, width, height, slices)
}

static KEPT: AtomicBool = AtomicBool::new(false);
static GATHERED: AtomicBool = AtomicBool::new(false);
static SKY_SAMPLED: AtomicBool = AtomicBool::new(false);
static LAST_SKY_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

pub(crate) struct Views {
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    pub(crate) stencil: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    pub(crate) sky_probe: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    pub(crate) img_fmt: i32,
    pub(crate) depth_fmt: i32,
    pub(crate) depth_slot: (usize, u64),
    pub(crate) stencil_fmt: i32,
    pub(crate) sky_probe_fmt: i32,
    pub(crate) sky_probe_slot: (usize, u64),
}

/// Half-rate cadence for the temporally smoothed probe update (`keep` + `mean`
/// in `Radiance`, `place` + `gather` in `Resolve`). Always runs until both
/// `KEPT` and `GATHERED` are populated; `frame_ms` uses wall-clock elapsed time
/// so the EMA settling rate stays unchanged when skipping odd frames.
fn should_refresh(kept: bool, gathered: bool, frame: u64) -> bool {
    !kept || !gathered || (frame & 1) == 0
}

/// Whether [`after`] reads and/or writes `Pass::{cells,points}` for `(role, constant, refresh, sample_sky)`.
fn buffer_access(role: Role, constant: f32, refresh: bool, will_sample_sky: bool) -> (bool, bool) {
    match role {
        Role::Radiance => (true, refresh),
        // Dynamic refresh runs `place` + `gather` (writing `cells`/`points`) then `raise`;
        // constant mode and skipped half-rate frames only run `raise`, which still loads
        // `cells[CELLS]` unconditionally.
        Role::Resolve { .. } => (true, constant == 0.0 && refresh),
        Role::Air | Role::Alpha => (true, false),
        Role::Reflect => (true, will_sample_sky),
    }
}

/// Whether [`after`] should dispatch for `role` given the configured `constant`
/// mode, whether `Radiance` (`kept`) and dynamic `Resolve` (`gathered`) have
/// populated `Pass::{cells,points}` at least once, and whether this frame
/// refreshes the probe grid.
#[allow(clippy::too_many_arguments)]
fn role_ready(
    role: Role,
    constant: f32,
    kept: bool,
    gathered: bool,
    refresh: bool,
    air_m: f32,
    alpha_m: f32,
    reflect_m: f32,
    will_sample_sky: bool,
) -> bool {
    match role {
        Role::Radiance => constant == 0.0 && refresh,
        Role::Air => kept && gathered && constant == 0.0 && air_m > 0.0,
        Role::Alpha => kept && gathered && constant == 0.0 && alpha_m > 0.0,
        Role::Reflect => constant == 0.0 && ((kept && gathered && reflect_m > 0.0) || will_sample_sky),
        Role::Resolve { .. } => true,
    }
}

fn said_bit(role: Role, gathered: bool, has_sky: bool) -> u32 {
    match role {
        Role::Radiance => 1 << 0,
        Role::Resolve { cb: false } => if gathered { 1 << 2 } else { 1 << 1 },
        Role::Resolve { cb: true } => if gathered { 1 << 4 } else { 1 << 3 },
        Role::Air => 1 << 5,
        Role::Alpha => 1 << 6,
        Role::Reflect => if has_sky { 1 << 8 } else { 1 << 7 },
    }
}

pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    let Some(pass) = pass() else { return false };
    let (level, mut constant) = match set() {
        Set::Off => return false,
        Set::Estimate(level) => (level, 0.0f32),
        Set::Constant(level) => (0.0, level),
    };
    let kept = KEPT.load(Ordering::Acquire);
    let gathered = GATHERED.load(Ordering::Acquire);
    let frame = crate::frame::current();
    let refresh = should_refresh(kept, gathered, frame);
    let sky_m = sky();
    let want_sky = role == Role::Reflect
        && constant == 0.0
        && sky_m > 0.0
        && views.sky_probe.is_some()
        && (!SKY_SAMPLED.load(Ordering::Acquire) || (refresh && LAST_SKY_FRAME.load(Ordering::Relaxed) != frame));
    let reflect_m = reflect();
    if !role_ready(role, constant, kept, gathered, refresh, air(), alpha(), reflect_m, want_sky) {
        return false;
    }
    let will_sample_sky = want_sky && LAST_SKY_FRAME.swap(frame, Ordering::Relaxed) != frame;
    let will_cap_reflect = role == Role::Reflect && kept && gathered && constant == 0.0 && reflect_m > 0.0;
    if role == Role::Reflect && !will_sample_sky && !will_cap_reflect {
        return false;
    }
    // If Radiance hasn't populated cells yet, fall back to depth-shaded ambient + upper spike clamp
    // instead of leaving the entire scene pitch dark!
    if matches!(role, Role::Resolve { .. }) && constant == 0.0 && !kept {
        constant = 0.09;
    }
    let params = v2_params();
    static SAID_MASK: AtomicU32 = AtomicU32::new(0);
    let bit = said_bit(role, gathered, views.sky_probe.is_some());
    if (SAID_MASK.load(Ordering::Relaxed) & bit) == 0 && (SAID_MASK.fetch_or(bit, Ordering::Relaxed) & bit) == 0 {
        tracing::warn!(
            ?role,
            v2 = pass.v2,
            quality = ?pass.quality,
            grid = ?(pass.grid.cx, pass.grid.cy, pass.grid.px, pass.grid.py),
            size = ?views.size,
            slices = views.slices,
            level,
            constant,
            kept,
            gathered,
            air = air(),
            reflect = reflect_m,
            most = most(),
            sky = sky_m,
            shade_lift = params.shade_lift,
            ao = params.ao,
            bounce = params.bounce,
            hemi = params.hemi,
            img_fmt = views.img_fmt,
            depth_fmt = views.depth_fmt,
            depth_slot = ?views.depth_slot,
            has_stencil = views.stencil.is_some(),
            stencil_fmt = views.stencil_fmt,
            has_sky_probe = views.sky_probe.is_some(),
            sky_probe_fmt = views.sky_probe_fmt,
            sky_probe_slot = ?views.sky_probe_slot,
            "RDNA1 dynamic GI active"
        );
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let (reads, writes) = buffer_access(role, constant, refresh, will_sample_sky);
    if reads {
        list.note_ambient_read();
    }
    if writes {
        list.note_ambient_write();
    }
    let [strength, radius] = shade();
    let dt_ms = frame_ms(role);
    let cpp_role = role;
    let aux_mult = match role {
        Role::Alpha => alpha(),
        Role::Resolve { .. } => sky_m,
        _ => air(),
    };
    let base_words = pack_constants(
        cpp_role,
        level,
        constant,
        strength,
        radius,
        views.size[0],
        views.size[1],
        dt_ms,
        aux_mult,
        reflect_m,
        most(),
    );
    let words = pack_constants_v2(base_words, params, frame);
    let num_consts: u32 = if pass.v2 { 20 } else { 14 };
    let (dx, dy, dz) = dispatch_dims_for(cpp_role, pass.grid, pass.v2, views.size[0], views.size[1], views.slices);
    let (cx_d, cy_d, cz_d) = pass.grid.cell_dispatch();
    let (px_d, py_d, pz_d) = pass.grid.probe_dispatch();
    let l = &list.list;
    // SAFETY: open command list with shader-visible descriptor heap bound;
    // views belong to that heap and buffers are kept alive by `list.keep`.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, num_consts, words.as_ptr().cast(), 0);
        if let Some(depth) = views.depth {
            l.SetComputeRootDescriptorTable(1, depth);
        }
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        match role {
            Role::Radiance => {
                // Order the title's radiance UAV write (RAW on `image`) and any
                // prior same-list read of `cells` (WAR) before `keep` writes `cells`.
                crate::barriers::compute_uav_global(list);
                crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                l.SetPipelineState(&pass.keep);
                l.Dispatch(dx, dy, dz);
                crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                l.SetPipelineState(&pass.mean);
                l.Dispatch(1, 1, 1);
                crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                KEPT.store(true, Ordering::Release);
            }
            Role::Air | Role::Alpha => {
                crate::barriers::compute_uav_global(list);
                l.SetPipelineState(&pass.air);
                l.Dispatch(dx, dy, dz);
                crate::barriers::compute_uav_global(list);
            }
            Role::Reflect => {
                if will_sample_sky && let Some(sky_h) = views.sky_probe {
                    crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                    l.SetComputeRootSignature(&pass.root_sky);
                    l.SetComputeRoot32BitConstants(0, num_consts, words.as_ptr().cast(), 0);
                    l.SetComputeRootDescriptorTable(1, sky_h);
                    l.SetComputeRootUnorderedAccessView(2, pass.cells.GetGPUVirtualAddress());
                    l.SetPipelineState(&pass.sample_sky);
                    l.Dispatch(1, 1, 1);
                    crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                    SKY_SAMPLED.store(true, Ordering::Release);
                    if will_cap_reflect {
                        l.SetComputeRootSignature(&pass.root);
                        l.SetComputeRoot32BitConstants(0, num_consts, words.as_ptr().cast(), 0);
                        l.SetComputeRootDescriptorTable(2, views.image);
                        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                    }
                }
                if will_cap_reflect {
                    crate::barriers::compute_uav_global(list);
                    l.SetPipelineState(&pass.reflect);
                    l.Dispatch(dx, dy, dz);
                    crate::barriers::compute_uav_global(list);
                }
            }
            Role::Resolve { .. } => {
                if constant == 0.0 && refresh {
                    // `place` + `gather` only read depth and `cells`/`points`, so run them
                    // before waiting on the title's `light` UAV write (`CS_ScreenProbes_TemporalResolve`),
                    // letting them overlap with the title's resolve pass. Wait on `cells`
                    // before `place` (WAR vs any earlier same-list `gather`), on `cells` +
                    // `points` before `gather` (RAW `place -> gather`, WAR vs prior readers
                    // of `points`), and on `points` before `raise` (RAW `gather -> raise`
                    // and any later same-list `Air`/`Alpha`/`Reflect`).
                    crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                    l.SetPipelineState(&pass.place);
                    l.Dispatch(cx_d, cy_d, cz_d);
                    crate::barriers::compute_uav_buffers(list, &[&pass.cells, &pass.points]);
                    l.SetPipelineState(&pass.gather);
                    l.Dispatch(px_d, py_d, pz_d);
                    crate::barriers::compute_uav_buffers(list, &[&pass.points]);
                    GATHERED.store(true, Ordering::Release);
                }
                crate::barriers::compute_uav_global(list);
                if let Some(stencil) = views.stencil {
                    // Switching root signatures invalidates prior root bindings in D3D12.
                    l.SetComputeRootSignature(&pass.root_st);
                    l.SetComputeRoot32BitConstants(0, num_consts, words.as_ptr().cast(), 0);
                    if let Some(depth) = views.depth {
                        l.SetComputeRootDescriptorTable(1, depth);
                    }
                    l.SetComputeRootDescriptorTable(2, views.image);
                    l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                    l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                    l.SetComputeRootDescriptorTable(5, stencil);
                    if constant == 0.0 && refresh {
                        crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                        l.SetPipelineState(&pass.tally_ext);
                        l.Dispatch(1, 1, 1);
                        crate::barriers::compute_uav_buffers(list, &[&pass.cells]);
                    }
                    l.SetPipelineState(&pass.raise_st);
                } else {
                    l.SetPipelineState(&pass.raise);
                }
                l.Dispatch(dx, dy, dz);
                crate::barriers::compute_uav_global(list);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ambient_modes() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.85"), Set::Estimate(0.85));
        assert_eq!(parse("constant:0.12"), Set::Constant(0.12));
    }

    #[test]
    fn detects_all_four_shader_roles() {
        assert_eq!(role_of(b"xxxCS_ScreenProbes_TemporalResolve_yyy"), Some(Role::Resolve { cb: false }));
        assert_eq!(role_of(b"xxxCS_ScreenProbes_TemporalResolve_CB_a1c765aa"), Some(Role::Resolve { cb: true }));
        assert_eq!(role_of(b"xxxCS_CacheScreenSpaceRadiance_yyy"), Some(Role::Radiance));
        assert_eq!(role_of(b"xxxCS_AccumulateLocalLightInscatteringVolume_yyy"), Some(Role::Air));
        assert_eq!(role_of(b"sr_tracing:CS_RayMiss_de6b91a6"), Some(Role::Reflect));
        assert_eq!(role_of(b"..indirect_light_probes:CS_SpatialFilterAlpha_08e7839f_Wrapped.."), Some(Role::Alpha));
        assert_eq!(role_of(b"..CS_VarianceFilterAlpha_b92710bc_Wrapped.."), None);
        assert_eq!(role_of(b"unrelated_shader"), None);
    }

    #[test]
    fn pack_constants_disables_instant_jump_and_uses_slow_follow() {
        let c = pack_constants(Role::Radiance, 1.25, 0.0, 0.5, 0.45, 960, 544, 33.0, 1.5, 0.75, 1.0);
        let follow = f32::from_bits(c[8]);
        let jump = f32::from_bits(c[11]);
        let dt_s = f32::from_bits(c[13]);
        assert_eq!(jump, 0.0);
        assert!((follow - (1.0 - (-33.0_f32 / 750.0).exp())).abs() < 1e-6);
        assert!((dt_s - 0.033).abs() < 1e-6);
    }

    #[test]
    fn parse_most_handles_defaults_and_invalid_values() {
        assert_eq!(parse_most(None), 1.0);
        assert_eq!(parse_most(Some("0")), 0.0);
        assert_eq!(parse_most(Some("4.0")), 4.0);
        assert_eq!(parse_most(Some("-1")), 1.0);
        assert_eq!(parse_most(Some("nan")), 1.0);
        assert_eq!(parse_most(Some("inf")), 1.0);
    }

    #[test]
    fn pack_constants_routes_most_by_role() {
        let resolve = pack_constants(Role::Resolve { cb: false }, 1.25, 0.0, 0.5, 0.45, 960, 544, 33.0, 1.5, 0.75, 1.0);
        let reflect = pack_constants(Role::Reflect, 1.25, 0.0, 0.5, 0.45, 960, 544, 33.0, 1.5, 0.75, 1.0);
        assert_eq!(f32::from_bits(resolve[9]), 1.0);
        assert_eq!(f32::from_bits(reflect[9]), 0.75);
    }

    /// Mirrors AURA v1.1.1 `c62a294` with `ambient_rdna1.hlsl` constants (`level=1.25`,
    /// `0.55`/`0.45` blend, knee `4.5`, `lit_cap = room * 2.5 + 0.25`): a figure near
    /// the camera with sky light left on it by the title stays bounded at the default
    /// `most = 1.0`, whereas `4.0` feeds back past 10x the shaded surround.
    #[test]
    fn a_figure_near_the_eye_does_not_light_itself_up() {
        let (level, room, a_fig, f, sky) = (1.25_f32, 0.05_f32, 0.7_f32, 0.6_f32, 50.0_f32);
        let floor = (room * (0.40 * level)).max(0.028);
        let env_found = ((0.55 * (room * 0.5) + 0.45 * room) * level).max(floor);
        let settled_ratio = |bound: f32| {
            let mut light = env_found;
            for _ in 0..200 {
                let raw = a_fig * light;
                let rad = (raw / (1.0 + raw / 4.5)).min(room * 2.5 + 0.25);
                let all = f * rad + (1.0 - f) * (room * 0.5);
                let found = ((0.55 * all + 0.45 * room) * level).max(floor);
                light = sky.min(found * bound).max(found);
            }
            light / env_found
        };
        let old_ratio = settled_ratio(4.0);
        let default_ratio = settled_ratio(parse_most(None));
        assert!(old_ratio > 10.0, "expected feedback runaway at 4.0, got {old_ratio}");
        assert!(default_ratio < 1.25, "expected bounded light at default most, got {default_ratio}");
    }

    #[test]
    fn quality_presets_and_grid_alignment() {
        assert_eq!(parse_quality(None), Quality::Fast);
        assert_eq!(parse_quality(Some("fast")), Quality::Fast);
        assert_eq!(parse_quality(Some("Balanced")), Quality::Balanced);
        assert_eq!(parse_quality(Some("high")), Quality::High);
        assert_eq!(parse_quality(Some("unknown")), Quality::Fast);
        for q in [Quality::Fast, Quality::Balanced, Quality::High] {
            let g = q.grid();
            // `gather` tiles `CELLS` in groups of 64 without an inner bounds guard.
            assert_eq!(g.cells() % 64, 0, "{q:?} cells must be a multiple of 64");
            let (cdx, cdy, _) = g.cell_dispatch();
            assert!(cdx * 8 >= g.cx && cdy * 4 >= g.cy);
            let (pdx, pdy, _) = g.probe_dispatch();
            assert!(pdx * 8 >= g.px && pdy * 8 >= g.py);
            assert!(!q.bytecode().keep.is_empty());
        }
    }

    #[test]
    fn all_ambient_dxil_blobs_are_valid() {
        let mut count = 0usize;
        for use_v2 in [false, true] {
            for q in [Quality::Fast, Quality::Balanced, Quality::High] {
                let bc = q.bytecode_for(use_v2);
                for (name, blob) in [
                    ("keep", bc.keep),
                    ("mean", bc.mean),
                    ("place", bc.place),
                    ("gather", bc.gather),
                    ("tally_ext", bc.tally_ext),
                    ("raise", bc.raise),
                    ("raise_st", bc.raise_st),
                    ("air", bc.air),
                    ("reflect", bc.reflect),
                    ("sample_sky", bc.sample_sky),
                ] {
                    assert!(blob.len() >= 32, "v2={use_v2}/{q:?}/{name} too short: {}", blob.len());
                    assert_eq!(&blob[..4], b"DXBC", "v2={use_v2}/{q:?}/{name} missing DXBC header");
                    assert!(blob[4..20].iter().any(|&b| b != 0), "v2={use_v2}/{q:?}/{name} unsigned DXBC digest");
                    let parts = u32::from_le_bytes(blob[28..32].try_into().unwrap()) as usize;
                    let table_end = 32 + parts * 4;
                    assert!(blob.len() >= table_end, "v2={use_v2}/{q:?}/{name} truncated chunk table");
                    let has_rts0 = (0..parts).any(|i| {
                        let off = u32::from_le_bytes(blob[32 + i * 4..36 + i * 4].try_into().unwrap()) as usize;
                        blob.get(off..off + 4) == Some(b"RTS0")
                    });
                    assert!(has_rts0, "v2={use_v2}/{q:?}/{name} missing RTS0 chunk");
                    count += 1;
                }
            }
        }
        assert_eq!(count, 60);
    }

    #[test]
    fn v2_knobs_layout_and_constants_match_hlsl() {
        assert!(!parse_bool(None));
        assert!(!parse_bool(Some("")));
        assert!(!parse_bool(Some("0")));
        assert!(!parse_bool(Some("off")));
        assert!(!parse_bool(Some("false")));
        assert!(!parse_bool(Some("garbage")));
        for truthy in ["1", "on", "TRUE", " yes "] {
            assert!(parse_bool(Some(truthy)), "{truthy:?}");
        }
        assert_eq!(parse_scale(None), 1.0);
        assert_eq!(parse_scale(Some("0")), 0.0);
        assert_eq!(parse_scale(Some("1.75")), 1.75);
        assert_eq!(parse_scale(Some("99.0")), 4.0);
        assert_eq!(parse_scale(Some("-0.5")), 1.0);
        assert_eq!(parse_scale(Some("nan")), 1.0);
        assert_eq!(parse_scale(Some("inf")), 1.0);

        let g = Quality::Balanced.grid();
        assert_eq!(g.cell_bytes_for(false), (2 * 48 * 28 + 3) * 16);
        assert_eq!(g.cell_bytes_for(true), (2 * 48 * 28 + 8) * 16);
        assert_eq!(dispatch_dims_for(Role::Resolve { cb: false }, g, false, 1120, 624, 1), (140, 78, 1));
        assert_eq!(dispatch_dims_for(Role::Resolve { cb: false }, g, true, 1120, 624, 1), (70, 39, 1));
        assert_eq!(dispatch_dims_for(Role::Resolve { cb: true }, g, true, 1121, 625, 1), (71, 40, 1));
        assert_eq!(dispatch_dims_for(Role::Reflect, g, true, 560, 312, 1), (70, 39, 1));

        let base = pack_constants(Role::Resolve { cb: false }, 1.25, 0.0, 0.5, 0.45, 1120, 624, 33.0, 0.35, 0.75, 1.0);
        let p = V2Params { shade_lift: 1.2, ao: 1.5, bounce: 0.8, hemi: 1.1 };
        let w = pack_constants_v2(base, p, 0x1_002A);
        assert_eq!(&w[..14], &base[..]);
        assert_eq!(f32::from_bits(w[14]), 1.2);
        assert_eq!(f32::from_bits(w[15]), 1.5);
        assert_eq!(f32::from_bits(w[16]), 0.8);
        assert_eq!(f32::from_bits(w[17]), 1.1);
        assert_eq!(w[18], 0x002A);
        assert_eq!(w[19], 0);
    }

    #[test]
    fn distinguishes_depth_and_stencil_views() {
        assert_eq!(std::mem::offset_of!(D3D12_SHADER_RESOURCE_VIEW_DESC, Anonymous), 16);

        // Single-mip plane-0 depth SRV (MipLevels=1 at word 5, PlaneSlice=0 at word 6)
        // must NOT be misclassified as stencil.
        let depth_srv = depth_srv_words(19).unwrap();
        assert_eq!(depth_srv[0], 21);
        assert_eq!(depth_srv[5], 1);
        assert_eq!(depth_srv[6], 0);
        assert!(!is_stencil_srv_desc(&depth_srv));

        let r32_depth = depth_srv_words(39).unwrap();
        assert_eq!(r32_depth[0], 41);
        assert!(!is_stencil_srv_desc(&r32_depth));

        let stencil_srv = stencil_srv_words(19).unwrap();
        assert_eq!(stencil_srv[0], 22);
        assert_eq!(stencil_srv[6], 1);
        assert!(is_stencil_srv_desc(&stencil_srv));

        let mut console_stencil = [0u32; 10];
        console_stencil[0] = 120; // maps to 47 (X24_TYPELESS_G8_UINT)
        assert!(is_stencil_srv_desc(&console_stencil));

        let mut plane1 = [0u32; 10];
        plane1[0] = 19;
        plane1[1] = 4;
        plane1[6] = 1;
        assert!(is_stencil_srv_desc(&plane1));

        let cube = cube_srv_words(67);
        assert_eq!(cube[0], 67);
        assert_eq!(cube[1], D3D12_SRV_DIMENSION_TEXTURECUBE.0 as u32);

        assert!(is_depth_resource_format(19) && is_depth_resource_format(40) && !is_depth_resource_format(28));
        assert!(is_stencil_resource_format(19) && is_stencil_resource_format(45) && !is_stencil_resource_format(41));
        assert_eq!(Quality::Fast.grid().cell_bytes(), (2 * 32 * 18 + 3) * 16);
        assert_eq!(parse_sky(None), 0.35);
        assert_eq!(parse_sky(Some("0")), 0.0);
        assert_eq!(parse_sky(Some("-2")), 0.35);
    }

    #[test]
    fn should_refresh_runs_half_rate_after_startup() {
        // Always refresh until both Radiance and dynamic Resolve have run, even on odd frames.
        for (kept, gathered) in [(false, false), (true, false), (false, true)] {
            assert!(should_refresh(kept, gathered, 1));
            assert!(should_refresh(kept, gathered, 2));
        }
        assert!(should_refresh(true, true, 0));
        assert!(!should_refresh(true, true, 1));
        assert!(should_refresh(true, true, 2));
        assert!(!should_refresh(true, true, 3));
    }

    #[test]
    fn buffer_access_matches_dispatched_stages() {
        assert_eq!(buffer_access(Role::Radiance, 0.0, true, false), (true, true));
        assert_eq!(buffer_access(Role::Radiance, 0.0, false, false), (true, false));
        assert_eq!(buffer_access(Role::Radiance, 0.15, true, false), (true, true));
        assert_eq!(buffer_access(Role::Resolve { cb: false }, 0.0, true, false), (true, true));
        assert_eq!(buffer_access(Role::Resolve { cb: false }, 0.0, false, false), (true, false));
        assert_eq!(buffer_access(Role::Resolve { cb: true }, 0.09, true, false), (true, false));
        assert_eq!(buffer_access(Role::Air, 0.0, true, false), (true, false));
        assert_eq!(buffer_access(Role::Alpha, 0.0, true, false), (true, false));
        assert_eq!(buffer_access(Role::Reflect, 0.0, true, false), (true, false));
        assert_eq!(buffer_access(Role::Reflect, 0.0, true, true), (true, true));
    }

    #[test]
    fn role_ready_gates_startup_half_rate_and_constant_mode() {
        // Frame 0 before Radiance/Resolve: only Radiance and Resolve (fallback) run.
        assert!(role_ready(Role::Radiance, 0.0, false, false, true, 1.5, 1.0, 0.75, false));
        assert!(role_ready(Role::Resolve { cb: false }, 0.0, false, false, true, 1.5, 1.0, 0.75, false));
        // Reflect also wakes before gathered when sampling the sky probe cube.
        assert!(role_ready(Role::Reflect, 0.0, false, false, true, 1.5, 1.0, 0.0, true));
        for role in [Role::Air, Role::Alpha, Role::Reflect] {
            assert!(!role_ready(role, 0.0, false, false, true, 1.5, 1.0, 0.75, false));
            // After Radiance but before dynamic Resolve gather: points[AVG_BASE..] is still zeroed.
            assert!(!role_ready(role, 0.0, true, false, true, 1.5, 1.0, 0.75, false));
            assert!(!role_ready(role, 0.0, false, true, true, 1.5, 1.0, 0.75, false));
            // Ready once both Radiance and dynamic Resolve have run (even on non-refresh frames).
            assert!(role_ready(role, 0.0, true, true, true, 1.5, 1.0, 0.75, false));
            assert!(role_ready(role, 0.0, true, true, false, 1.5, 1.0, 0.75, false));
        }
        // Non-refresh odd frame skips Radiance while keeping Resolve (`raise`) active.
        assert!(!role_ready(Role::Radiance, 0.0, true, true, false, 1.5, 1.0, 0.75, false));
        assert!(role_ready(Role::Resolve { cb: false }, 0.0, true, true, false, 1.5, 1.0, 0.75, false));
        // Disabled multiplier suppresses the corresponding pass.
        assert!(!role_ready(Role::Air, 0.0, true, true, true, 0.0, 1.0, 0.75, false));
        assert!(!role_ready(Role::Alpha, 0.0, true, true, true, 1.5, 0.0, 0.75, false));
        assert!(!role_ready(Role::Reflect, 0.0, true, true, true, 1.5, 1.0, 0.0, false));
        // Constant mode runs only Resolve; Radiance skips wasted keep+mean work.
        assert!(role_ready(Role::Resolve { cb: false }, 0.15, false, false, true, 1.5, 1.0, 0.75, false));
        for role in [Role::Radiance, Role::Air, Role::Alpha, Role::Reflect] {
            assert!(!role_ready(role, 0.15, true, true, true, 1.5, 1.0, 0.75, false));
        }
    }
}
