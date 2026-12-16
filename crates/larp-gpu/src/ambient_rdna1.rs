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

use crate::host::{HostList, host};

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
/// Where `CS_SpatialFilterAlpha` writes its volume (R11G11B10_FLOAT, 32x16x64).
pub(crate) const ALPHA: (usize, u64) = (1, 24);

/// Whether a title SRV description targets a stencil plane rather than depth.
pub(crate) fn is_stencil_srv_desc(words: &[u32; 10]) -> bool {
    matches!(crate::resource::pc_format(words[0]), 22 | 47) || (words[1] == 4 && words[5] == 1)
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
        // `[0..CELLS)` radiance, `[CELLS]` room mean, `[CELLS+1..2*CELLS]` positions,
        // `[2*CELLS+1]` (`EXT_IDX`) smoothed exterior median luminance.
        (2 * self.cells() + 2) * 16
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
        macro_rules! bundle {
            ($preset:literal) => {
                StageBytecode {
                    keep: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_keep.dxil")),
                    mean: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_mean.dxil")),
                    place: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_place.dxil")),
                    gather: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_gather.dxil")),
                    tally_ext: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_tally_ext.dxil")),
                    raise: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_raise.dxil")),
                    raise_st: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_raise_st.dxil")),
                    air: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_air.dxil")),
                    reflect: include_bytes!(concat!(env!("OUT_DIR"), "/ambient_", $preset, "_reflect.dxil")),
                }
            };
        }
        match self {
            Quality::Fast => bundle!("fast"),
            Quality::Balanced => bundle!("balanced"),
            Quality::High => bundle!("high"),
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
}

struct Pass {
    grid: Grid,
    quality: Quality,
    root: ID3D12RootSignature,
    root_st: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    tally_ext: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    raise_st: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}

// SAFETY: D3D12 pipeline states, root signatures, and default-heap resources are thread-safe.
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

fn make() -> windows::core::Result<Pass> {
    let h = host().ok_or_else(windows::core::Error::empty)?;
    let device = &h.device;
    let q = quality();
    let grid = q.grid();
    let bc = q.bytecode();
    // SAFETY: root signatures are embedded in the DXC-compiled shader blobs.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bc.keep)? };
    let root_st: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bc.tally_ext)? };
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
    let cells = h.uav_buffer(crate::hostmem::Pool::Copies, grid.cell_bytes()).ok_or_else(windows::core::Error::empty)?;
    let points = h.uav_buffer(crate::hostmem::Pool::Copies, grid.point_bytes()).ok_or_else(windows::core::Error::empty)?;
    Ok(Pass {
        grid,
        quality: q,
        root,
        root_st,
        keep,
        mean,
        place,
        gather,
        tally_ext,
        raise,
        raise_st,
        air,
        reflect,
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

fn dispatch_dims(role: Role, grid: Grid, width: u32, height: u32, slices: u32) -> (u32, u32, u32) {
    match role {
        Role::Radiance => grid.cell_dispatch(),
        Role::Air | Role::Alpha => (width.div_ceil(8), height.div_ceil(8), slices.div_ceil(2)),
        Role::Reflect | Role::Resolve { .. } => (width.div_ceil(8), height.div_ceil(8), 1),
    }
}

static KEPT: AtomicBool = AtomicBool::new(false);
static GATHERED: AtomicBool = AtomicBool::new(false);

pub(crate) struct Views {
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    pub(crate) stencil: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    pub(crate) img_fmt: i32,
    pub(crate) depth_fmt: i32,
    pub(crate) depth_slot: (usize, u64),
    pub(crate) stencil_fmt: i32,
}

/// Half-rate cadence for the temporally smoothed probe update (`keep` + `mean`
/// in `Radiance`, `place` + `gather` in `Resolve`). Always runs until both
/// `KEPT` and `GATHERED` are populated; `frame_ms` uses wall-clock elapsed time
/// so the EMA settling rate stays unchanged when skipping odd frames.
fn should_refresh(kept: bool, gathered: bool, frame: u64) -> bool {
    !kept || !gathered || (frame & 1) == 0
}

/// Whether [`after`] reads and/or writes `Pass::{cells,points}` for `(role, constant, refresh)`.
fn buffer_access(role: Role, constant: f32, refresh: bool) -> (bool, bool) {
    match role {
        Role::Radiance => (true, refresh),
        // Dynamic refresh runs `place` + `gather` (writing `cells`/`points`) then `raise`;
        // constant mode and skipped half-rate frames only run `raise`, which still loads
        // `cells[CELLS]` unconditionally.
        Role::Resolve { .. } => (true, constant == 0.0 && refresh),
        Role::Air | Role::Alpha | Role::Reflect => (true, false),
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
) -> bool {
    match role {
        Role::Radiance => constant == 0.0 && refresh,
        Role::Air => kept && gathered && constant == 0.0 && air_m > 0.0,
        Role::Alpha => kept && gathered && constant == 0.0 && alpha_m > 0.0,
        Role::Reflect => kept && gathered && constant == 0.0 && reflect_m > 0.0,
        Role::Resolve { .. } => true,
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
    let refresh = should_refresh(kept, gathered, crate::frame::current());
    if !role_ready(role, constant, kept, gathered, refresh, air(), alpha(), reflect()) {
        return false;
    }
    // If Radiance hasn't populated cells yet, fall back to depth-shaded ambient + upper spike clamp
    // instead of leaving the entire scene pitch dark!
    if matches!(role, Role::Resolve { .. }) && constant == 0.0 && !kept {
        constant = 0.09;
    }
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.load(Ordering::Relaxed) < 8 && SAID.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(
            ?role,
            quality = ?pass.quality,
            grid = ?(pass.grid.cx, pass.grid.cy, pass.grid.px, pass.grid.py),
            size = ?views.size,
            slices = views.slices,
            level,
            constant,
            kept,
            gathered,
            air = air(),
            reflect = reflect(),
            most = most(),
            img_fmt = views.img_fmt,
            depth_fmt = views.depth_fmt,
            depth_slot = ?views.depth_slot,
            has_stencil = views.stencil.is_some(),
            stencil_fmt = views.stencil_fmt,
            "RDNA1 dynamic GI active"
        );
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let (reads, writes) = buffer_access(role, constant, refresh);
    if reads {
        list.note_ambient_read();
    }
    if writes {
        list.note_ambient_write();
    }
    let [strength, radius] = shade();
    let dt_ms = frame_ms(role);
    let cpp_role = role;
    let words = pack_constants(
        cpp_role,
        level,
        constant,
        strength,
        radius,
        views.size[0],
        views.size[1],
        dt_ms,
        if role == Role::Alpha { alpha() } else { air() },
        reflect(),
        most(),
    );
    let (dx, dy, dz) = dispatch_dims(cpp_role, pass.grid, views.size[0], views.size[1], views.slices);
    let (cx_d, cy_d, cz_d) = pass.grid.cell_dispatch();
    let (px_d, py_d, pz_d) = pass.grid.probe_dispatch();
    let l = &list.list;
    // SAFETY: open command list with shader-visible descriptor heap bound;
    // views belong to that heap and buffers are kept alive by `list.keep`.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 14, words.as_ptr().cast(), 0);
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
                crate::barriers::compute_uav_global(list);
                l.SetPipelineState(&pass.reflect);
                l.Dispatch(dx, dy, dz);
                crate::barriers::compute_uav_global(list);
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
                    l.SetComputeRoot32BitConstants(0, 14, words.as_ptr().cast(), 0);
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
        for q in [Quality::Fast, Quality::Balanced, Quality::High] {
            let bc = q.bytecode();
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
            ] {
                assert!(blob.len() >= 32, "{q:?}/{name} too short: {}", blob.len());
                assert_eq!(&blob[..4], b"DXBC", "{q:?}/{name} missing DXBC header");
                assert!(blob[4..20].iter().any(|&b| b != 0), "{q:?}/{name} unsigned DXBC digest");
                let parts = u32::from_le_bytes(blob[28..32].try_into().unwrap()) as usize;
                let table_end = 32 + parts * 4;
                assert!(blob.len() >= table_end, "{q:?}/{name} truncated chunk table");
                let has_rts0 = (0..parts).any(|i| {
                    let off = u32::from_le_bytes(blob[32 + i * 4..36 + i * 4].try_into().unwrap()) as usize;
                    blob.get(off..off + 4) == Some(b"RTS0")
                });
                assert!(has_rts0, "{q:?}/{name} missing RTS0 chunk");
                count += 1;
            }
        }
        assert_eq!(count, 27);
    }

    #[test]
    fn distinguishes_depth_and_stencil_views() {
        let mut depth_srv = [0u32; 10];
        depth_srv[0] = 21; // R32_FLOAT_X8X24_TYPELESS
        depth_srv[1] = 4; // TEXTURE2D
        assert!(!is_stencil_srv_desc(&depth_srv));

        let mut stencil_srv = [0u32; 10];
        stencil_srv[0] = 22; // X32_TYPELESS_G8X24_UINT
        stencil_srv[1] = 4;
        assert!(is_stencil_srv_desc(&stencil_srv));

        let mut console_stencil = [0u32; 10];
        console_stencil[0] = 120; // maps to 47 (X24_TYPELESS_G8_UINT)
        assert!(is_stencil_srv_desc(&console_stencil));

        let mut plane1 = [0u32; 10];
        plane1[0] = 19;
        plane1[1] = 4;
        plane1[5] = 1;
        assert!(is_stencil_srv_desc(&plane1));

        assert!(is_depth_resource_format(19) && is_depth_resource_format(40) && !is_depth_resource_format(28));
        assert!(is_stencil_resource_format(19) && is_stencil_resource_format(45) && !is_stencil_resource_format(41));
        assert_eq!(Quality::Fast.grid().cell_bytes(), (2 * 32 * 18 + 2) * 16);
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
        assert_eq!(buffer_access(Role::Radiance, 0.0, true), (true, true));
        assert_eq!(buffer_access(Role::Radiance, 0.0, false), (true, false));
        assert_eq!(buffer_access(Role::Radiance, 0.15, true), (true, true));
        assert_eq!(buffer_access(Role::Resolve { cb: false }, 0.0, true), (true, true));
        assert_eq!(buffer_access(Role::Resolve { cb: false }, 0.0, false), (true, false));
        assert_eq!(buffer_access(Role::Resolve { cb: true }, 0.09, true), (true, false));
        assert_eq!(buffer_access(Role::Air, 0.0, true), (true, false));
        assert_eq!(buffer_access(Role::Alpha, 0.0, true), (true, false));
        assert_eq!(buffer_access(Role::Reflect, 0.0, true), (true, false));
    }

    #[test]
    fn role_ready_gates_startup_half_rate_and_constant_mode() {
        // Frame 0 before Radiance/Resolve: only Radiance and Resolve (fallback) run.
        assert!(role_ready(Role::Radiance, 0.0, false, false, true, 1.5, 1.0, 0.75));
        assert!(role_ready(Role::Resolve { cb: false }, 0.0, false, false, true, 1.5, 1.0, 0.75));
        for role in [Role::Air, Role::Alpha, Role::Reflect] {
            assert!(!role_ready(role, 0.0, false, false, true, 1.5, 1.0, 0.75));
            // After Radiance but before dynamic Resolve gather: points[AVG_BASE..] is still zeroed.
            assert!(!role_ready(role, 0.0, true, false, true, 1.5, 1.0, 0.75));
            assert!(!role_ready(role, 0.0, false, true, true, 1.5, 1.0, 0.75));
            // Ready once both Radiance and dynamic Resolve have run (even on non-refresh frames).
            assert!(role_ready(role, 0.0, true, true, true, 1.5, 1.0, 0.75));
            assert!(role_ready(role, 0.0, true, true, false, 1.5, 1.0, 0.75));
        }
        // Non-refresh odd frame skips Radiance while keeping Resolve (`raise`) active.
        assert!(!role_ready(Role::Radiance, 0.0, true, true, false, 1.5, 1.0, 0.75));
        assert!(role_ready(Role::Resolve { cb: false }, 0.0, true, true, false, 1.5, 1.0, 0.75));
        // Disabled multiplier suppresses the corresponding pass.
        assert!(!role_ready(Role::Air, 0.0, true, true, true, 0.0, 1.0, 0.75));
        assert!(!role_ready(Role::Alpha, 0.0, true, true, true, 1.5, 0.0, 0.75));
        assert!(!role_ready(Role::Reflect, 0.0, true, true, true, 1.5, 1.0, 0.0));
        // Constant mode runs only Resolve; Radiance skips wasted keep+mean work.
        assert!(role_ready(Role::Resolve { cb: false }, 0.15, false, false, true, 1.5, 1.0, 0.75));
        for role in [Role::Radiance, Role::Air, Role::Alpha, Role::Reflect] {
            assert!(!role_ready(role, 0.15, true, true, true, 1.5, 1.0, 0.75));
        }
    }
}
