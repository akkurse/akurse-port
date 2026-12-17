//! Opt-in Direct3D 12 Variable Rate Shading (Tier 1 per-draw and Tier 2
//! screen-space shading-rate image) for host `DIRECT` command lists.
//!
//! Disabled by default (`LARP_VRS=off`) for 100% backward compatibility and
//! near-zero recording overhead. Does not modify translated shaders, `HostShader`,
//! or pipeline blob names (`VSH5` cache untouched; all `LARP_VRS*` switches live
//! in `crate::pipeline::manifest::RUNTIME_ONLY`).
//!
//! # Environment variables
//! - `LARP_VRS`: `off` (default), `1x2`, `2x1`, `2x2` (Tier 1), `adaptive` or
//!   `foveated` (Tier 2, requires `ShadingRateImageTileSize == 16`).
//! - `LARP_VRS_MODE`: `all` (default), `lighting` (skips depth-writing passes),
//!   `alpha` (blended passes only), or `post` (`all` plus widens default max
//!   resolution from `1472x832` to `1920x1080`; `3840x2160` stays blocked).
//! - `LARP_VRS_POST`: `0` (default) or `1` to allow `1920x1080` post-upscale
//!   targets when `LARP_VRS_MAX_RES` is unset (still blocks `3840x2160`).
//! - `LARP_VRS_MAX_RES`: `WxH` (default `1472x832`, or `1920x1080` with `post`).
//! - `LARP_VRS_MIN_RES`: `WxH` (default `64x64`, rejects tiny/`1x1` targets).
//! - `LARP_VRS_SKIP_PS`: comma/semicolon/whitespace-separated hex shader-hash
//!   prefixes (at least 6 hex digits, e.g. `7c649c42,60aa3af5,2d0cace6`).
//! - `LARP_VRS_SKIP_DISCARD`: `1` (default) skips pixel shaders with GFX10
//!   `DB_SHADER_CONTROL.KILL_ENABLE` so alpha-tested foliage/wires stay `1x1`.
//! - `LARP_VRS_SKIP_IMAGE_STORE`: `0` (default) allows non-atomic `RWTexture2D`
//!   stores (e.g. terrain virtual-texture feedback) only on unreplaced opaque
//!   `num_rts >= 3` early-depth pixel shaders with no `KILL_ENABLE`, no buffer
//!   UAV writes, and zero GFX10/DXIL atomics or ROVs; set `1` to skip them too.
//! - `LARP_VRS_THRESH`: `low,high` perceptual contrast thresholds for Tier 2
//!   adaptive generation (default `0.035,0.115`, matching `vrs_adaptive.hlsl`).
//! - `LARP_VRS_FOVEA`: `inner,outer` normalized NDC radii (default `0.45,1.05`).
//! - `LARP_VRS_MAX_RATE`: `1x1`, `1x2`, `2x1`, or `2x2` (default `2x2`) capping
//!   the Tier 2 shader's `g_max_rate_flag` (`0.0`, `1.0` for 1D anisotropic, `2.0`).
//! - `LARP_VRS_DEPTH`: `1` (default) enables `vrs_adaptive_depth.dxil`
//!   (`-DUSE_DEPTH=1`) when the upscaler provides a readable reversed-Z depth SRV.
//! - `LARP_VRS_LOCK_CENTER`: `0` (default) or `1` (`FLAG_LOCK_CENTER`, forces
//!   unconditional `1x1` inside the crosshair/character ellipse).
//! - `LARP_VRS_HALO`: `1` (default) or `0` (`FLAG_NO_HALO`, skips 1-px tile
//!   border halo reads).
//! - `LARP_VRS_SHADER_DIR`: optional directory supplying/overriding
//!   `vrs_adaptive.dxil`, `vrs_adaptive_depth.dxil`, and `vrs_foveated.dxil`.
//!
//! # Barrier contract (`crate::barriers`)
//! The private `R8_UINT` shading-rate image is created with
//! `ID3D12Device::CreateCommittedResource` in
//! `D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE` and transitioned exclusively with
//! legacy `ResourceBarrier` (`SHADING_RATE_SOURCE` <-> `UNORDERED_ACCESS`),
//! never mixed with enhanced barriers. Title color/depth textures read by
//! [`before_upscale`] are kept in their existing enhanced-barrier
//! `NON_PIXEL_SHADER_RESOURCE` state with zero legacy transitions.

use std::borrow::Cow;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};

use larp_shader::{Container, FourCC, HwStage, native::StageIo, native_programs};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::host::{HostList, host};

/// Tile size assumed by `vrs_adaptive.hlsl` and `vrs_foveated.hlsl` (Turing/RDNA2).
const TILE_SIZE: u32 = 16;

/// Default resolution window: render-resolution passes (`<= 1472x832`), excluding
/// `1x1`/tiny LUTs, `1920x1080` post-upscale (unless `post`), and `3840x2160` HUD.
const DEFAULT_MAX_RES: (u32, u32) = (1472, 832);
const POST_MAX_RES: (u32, u32) = (1920, 1080);
const DEFAULT_MIN_RES: (u32, u32) = (64, 64);
const HUD_4K_RES: (u32, u32) = (3840, 2160);

/// Shader-visible descriptor ring: 64 slots x 3 descriptors (`u0`, `t0`, `t1`).
const RING_SLOTS: u32 = 64;
const RING_STRIDE: u32 = 3;
const RING_VIEWS: u32 = RING_SLOTS * RING_STRIDE;

/// Per-`HostList` cached `vrs_state` encoding (`0` = D3D12 `1x1` with `None`
/// combiners; in Tier 2, a same-size pinned image may remain parked in
/// `vrs_image`/`vrs_size` across skipped draws and is unbound by [`reset`]).
const STATE_DEFAULT: u8 = 0;
const STATE_IMAGE: u8 = 1 << 4;
const STATE_DIRTY: u8 = 1 << 7;

/// Tier 2 combiners: stage 1 passes per-draw `1x1` through (ignoring any unset
/// per-primitive rate), stage 2 overrides with the screen-space `R8_UINT` image.
const COMBINERS_IMAGE: [D3D12_SHADING_RATE_COMBINER; 2] = [
    D3D12_SHADING_RATE_COMBINER_PASSTHROUGH,
    D3D12_SHADING_RATE_COMBINER_OVERRIDE,
];

/// `vrs_adaptive.hlsl` / `vrs_foveated.hlsl` `g_flags` bitmask.
const FLAG_INPUT_SRGB: u32 = 1 << 0;
const FLAG_DISABLE_DEPTH: u32 = 1 << 1;
const FLAG_LOCK_CENTER: u32 = 1 << 2;
const FLAG_NO_HALO: u32 = 1 << 3;

/// AMD GFX10 `DB_SHADER_CONTROL` bits (Xbox Series X|S pixel shader stage info).
const DB_Z_EXPORT: u32 = 1 << 0;
const DB_STENCIL_TEST_VAL_EXPORT: u32 = 1 << 1;
const DB_STENCIL_OP_VAL_EXPORT: u32 = 1 << 2;
const DB_KILL_ENABLE: u32 = 1 << 6;
const DB_MASK_EXPORT: u32 = 1 << 8;
const DB_DEPTH_BEFORE_SHADER: u32 = 1 << 12;
const DB_POPS_ROV: u32 = 1 << 15;
const DB_UNSAFE_MASK: u32 =
    DB_Z_EXPORT | DB_STENCIL_TEST_VAL_EXPORT | DB_STENCIL_OP_VAL_EXPORT | DB_MASK_EXPORT | DB_POPS_ROV;

/// DXIL `SFI0` feature flags (`larp_shader::emit::shader`) unsafe under coarse VRS.
const SFI_STENCIL_REF: u64 = 0x0200;
const SFI_ROVS: u64 = 0x1000;
const SFI_ATOMIC_TYPED64: u64 = 0x40_0000;
const SFI_ATOMIC_HEAP64: u64 = 0x1000_0000;
const SFI_UNSAFE_MASK: u64 = SFI_STENCIL_REF | SFI_ROVS | SFI_ATOMIC_TYPED64 | SFI_ATOMIC_HEAP64;

/// Pipeline-level flags stored on `HostPipeline::vrs` (1 byte, zero hot-path hashing).
const PI_ELIGIBLE: u8 = 1 << 0;
const PI_DISCARD: u8 = 1 << 1;
const PI_DEPTH_WRITE: u8 = 1 << 2;
const PI_BLEND: u8 = 1 << 3;
const PI_IMAGE_STORE: u8 = 1 << 4;

/// Target-level flags stored on `draw::State::targets_vrs`.
const TI_HAS_RT: u8 = 1 << 0;
const TI_SAMPLES_OK: u8 = 1 << 1;
const TI_DIM_OK: u8 = 1 << 2;
const TI_SIZE_OK: u8 = 1 << 3;

const EMBED_ADAPTIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vrs_adaptive.dxil"));
const EMBED_ADAPTIVE_DEPTH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vrs_adaptive_depth.dxil"));
const EMBED_FOVEATED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vrs_foveated.dxil"));

/// Host VRS capabilities from `D3D12_FEATURE_DATA_D3D12_OPTIONS6`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Caps {
    /// `0` = unsupported, `1` = Tier 1, `2` = Tier 2.
    pub(crate) tier: u8,
    /// `ShadingRateImageTileSize` (`16` on Turing TU116).
    pub(crate) tile_size: u32,
    /// `AdditionalShadingRatesSupported` (`2x4`, `4x2`, `4x4`).
    pub(crate) additional_rates: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RateMode {
    #[default]
    Off,
    Rate1x2,
    Rate2x1,
    Rate2x2,
    Adaptive,
    Foveated,
}

impl RateMode {
    const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Rate1x2 => "1x2",
            Self::Rate2x1 => "2x1",
            Self::Rate2x2 => "2x2",
            Self::Adaptive => "adaptive",
            Self::Foveated => "foveated",
        }
    }

    const fn uses_image(self) -> bool {
        matches!(self, Self::Adaptive | Self::Foveated)
    }

    const fn tier1_rate(self) -> Option<(D3D12_SHADING_RATE, u8)> {
        match self {
            Self::Rate1x2 => Some((D3D12_SHADING_RATE_1X2, 1)),
            Self::Rate2x1 => Some((D3D12_SHADING_RATE_2X1, 4)),
            Self::Rate2x2 => Some((D3D12_SHADING_RATE_2X2, 5)),
            Self::Off | Self::Adaptive | Self::Foveated => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PassFilter {
    #[default]
    All,
    Lighting,
    Alpha,
}

impl PassFilter {
    const fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Lighting => "lighting",
            Self::Alpha => "alpha",
        }
    }
}

#[derive(Debug)]
struct Config {
    mode: RateMode,
    filter: PassFilter,
    allow_post: bool,
    allow_4k: bool,
    max_res: (u32, u32),
    min_res: (u32, u32),
    skip_discard: bool,
    skip_image_store: bool,
    skip_ps: Vec<String>,
    thresh_low: f32,
    thresh_high: f32,
    fovea_inner: f32,
    fovea_outer: f32,
    max_rate_flag: f32,
    use_depth: bool,
    lock_center: bool,
    no_halo: bool,
    shader_dir: Option<PathBuf>,
}

impl Config {
    fn from_env() -> Self {
        let mode_raw = std::env::var("LARP_VRS").ok();
        let (mode, mode_bad) = parse_rate_mode(mode_raw.as_deref());
        if mode_bad && let Some(raw) = mode_raw.as_deref() {
            tracing::warn!(
                value = raw.trim(),
                "LARP_VRS: expected off|1x2|2x1|2x2|adaptive|foveated; leaving VRS off"
            );
        }

        let filter_raw = std::env::var("LARP_VRS_MODE").ok();
        let (filter, mode_post, filter_bad) = parse_pass_filter(filter_raw.as_deref());
        if filter_bad && let Some(raw) = filter_raw.as_deref() {
            tracing::warn!(
                value = raw.trim(),
                "LARP_VRS_MODE: expected all|lighting|alpha|post; using all"
            );
        }
        let allow_post = mode_post || parse_bool_opt_in(std::env::var("LARP_VRS_POST").ok().as_deref());

        let max_raw = std::env::var("LARP_VRS_MAX_RES").ok();
        let (max_res, allow_4k) = match max_raw.as_deref().and_then(parse_res) {
            Some(explicit) => (explicit, explicit.0 >= HUD_4K_RES.0 && explicit.1 >= HUD_4K_RES.1),
            None => {
                if let Some(raw) = max_raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    tracing::warn!(value = raw, "LARP_VRS_MAX_RES: expected WxH; using default");
                }
                (if allow_post { POST_MAX_RES } else { DEFAULT_MAX_RES }, false)
            }
        };

        let min_raw = std::env::var("LARP_VRS_MIN_RES").ok();
        let min_res = match min_raw.as_deref().and_then(parse_res) {
            Some(explicit) => explicit,
            None => {
                if let Some(raw) = min_raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    tracing::warn!(value = raw, "LARP_VRS_MIN_RES: expected WxH; using default");
                }
                DEFAULT_MIN_RES
            }
        };

        let skip_discard = parse_bool_default_on(std::env::var("LARP_VRS_SKIP_DISCARD").ok().as_deref());
        let skip_image_store = parse_bool_opt_in(std::env::var("LARP_VRS_SKIP_IMAGE_STORE").ok().as_deref());
        let (skip_ps, bad_skip) = parse_skip_ps(std::env::var("LARP_VRS_SKIP_PS").ok().as_deref());
        if !bad_skip.is_empty() {
            tracing::warn!(
                ignored = ?bad_skip,
                "LARP_VRS_SKIP_PS: ignored entries (need 6..=64 hex characters)"
            );
        }

        let (thresh_low, thresh_high) = parse_f32_pair(std::env::var("LARP_VRS_THRESH").ok().as_deref())
            .filter(|&(a, b)| a >= 0.0 && b >= 0.0)
            .map_or((0.035, 0.115), |(a, b)| (a.min(1.0), b.min(1.0)));

        let (fovea_inner, fovea_outer) = parse_f32_pair(std::env::var("LARP_VRS_FOVEA").ok().as_deref())
            .map_or((0.45, 1.05), |(a, b)| {
                let inner = a.clamp(0.0, 2.0);
                let outer = b.clamp(inner + 1e-4, 2.5);
                (inner, outer)
            });

        let max_rate_raw = std::env::var("LARP_VRS_MAX_RATE").ok();
        let (max_rate_flag, max_rate_bad) = parse_max_rate_flag(max_rate_raw.as_deref());
        if max_rate_bad && let Some(raw) = max_rate_raw.as_deref() {
            tracing::warn!(
                value = raw.trim(),
                "LARP_VRS_MAX_RATE: expected 1x1|1x2|2x1|2x2; using 2x2"
            );
        }

        let use_depth = parse_bool_default_on(std::env::var("LARP_VRS_DEPTH").ok().as_deref());
        let lock_center = parse_bool_opt_in(std::env::var("LARP_VRS_LOCK_CENTER").ok().as_deref());
        let no_halo = !parse_bool_default_on(std::env::var("LARP_VRS_HALO").ok().as_deref());
        let shader_dir = std::env::var_os("LARP_VRS_SHADER_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let cfg = Self {
            mode,
            filter,
            allow_post,
            allow_4k,
            max_res,
            min_res,
            skip_discard,
            skip_image_store,
            skip_ps,
            thresh_low,
            thresh_high,
            fovea_inner,
            fovea_outer,
            max_rate_flag,
            use_depth,
            lock_center,
            no_halo,
            shader_dir,
        };
        if cfg.mode != RateMode::Off {
            tracing::info!(
                mode = cfg.mode.label(),
                filter = cfg.filter.label(),
                post = cfg.allow_post,
                min_res = format_args!("{}x{}", cfg.min_res.0, cfg.min_res.1),
                max_res = format_args!("{}x{}", cfg.max_res.0, cfg.max_res.1),
                skip_discard = cfg.skip_discard,
                skip_image_store = cfg.skip_image_store,
                skip_ps = cfg.skip_ps.len(),
                thresh = format_args!("{:.3},{:.3}", cfg.thresh_low, cfg.thresh_high),
                fovea = format_args!("{:.2},{:.2}", cfg.fovea_inner, cfg.fovea_outer),
                max_rate_flag = cfg.max_rate_flag,
                depth = cfg.use_depth,
                lock_center = cfg.lock_center,
                halo = !cfg.no_halo,
                "vrs: enabled"
            );
        }
        cfg
    }

    fn size_eligible(&self, w: u32, h: u32) -> bool {
        if w < self.min_res.0 || h < self.min_res.1 {
            return false;
        }
        if !self.allow_4k && w >= HUD_4K_RES.0 && h >= HUD_4K_RES.1 {
            return false;
        }
        w <= self.max_res.0 && h <= self.max_res.1
    }

    fn matches_skip_ps(&self, hash: &str) -> bool {
        if self.skip_ps.is_empty() {
            return false;
        }
        let lower = hash.to_ascii_lowercase();
        self.skip_ps.iter().any(|prefix| lower.starts_with(prefix))
    }

    fn shader_flags(&self, input_srgb: bool) -> u32 {
        let mut flags = 0u32;
        if input_srgb {
            flags |= FLAG_INPUT_SRGB;
        }
        if !self.use_depth {
            flags |= FLAG_DISABLE_DEPTH;
        }
        if self.lock_center {
            flags |= FLAG_LOCK_CENTER;
        }
        if self.no_halo {
            flags |= FLAG_NO_HALO;
        }
        flags
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();
/// Fast 1-byte shadow of `CONFIG.mode != Off`: `0` = uninit, `1` = off, `2` = on.
static ENABLED_FAST: AtomicU8 = AtomicU8::new(0);

fn config() -> &'static Config {
    CONFIG.get_or_init(|| {
        let cfg = Config::from_env();
        ENABLED_FAST.store(if cfg.mode == RateMode::Off { 1 } else { 2 }, Ordering::Release);
        cfg
    })
}

/// Whether `LARP_VRS` requested any mode other than `off`.
#[inline(always)]
pub(crate) fn enabled() -> bool {
    match ENABLED_FAST.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => config().mode != RateMode::Off,
    }
}

fn parse_rate_mode(raw: Option<&str>) -> (RateMode, bool) {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (RateMode::Off, false);
    };
    match s.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" | "1x1" => (RateMode::Off, false),
        "1x2" => (RateMode::Rate1x2, false),
        "2x1" => (RateMode::Rate2x1, false),
        "2x2" => (RateMode::Rate2x2, false),
        "adaptive" => (RateMode::Adaptive, false),
        "foveated" => (RateMode::Foveated, false),
        _ => (RateMode::Off, true),
    }
}

fn parse_pass_filter(raw: Option<&str>) -> (PassFilter, bool, bool) {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (PassFilter::All, false, false);
    };
    match s.to_ascii_lowercase().as_str() {
        "all" => (PassFilter::All, false, false),
        "lighting" => (PassFilter::Lighting, false, false),
        "alpha" => (PassFilter::Alpha, false, false),
        "post" => (PassFilter::All, true, false),
        _ => (PassFilter::All, false, true),
    }
}

fn parse_bool_opt_in(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn parse_bool_default_on(raw: Option<&str>) -> bool {
    !raw.map(str::trim)
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn parse_res(raw: &str) -> Option<(u32, u32)> {
    let s = raw.trim();
    let (w, h) = s.split_once(['x', 'X', ',', ':'])?;
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn parse_f32_pair(raw: Option<&str>) -> Option<(f32, f32)> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let (a, b) = s.split_once([',', ';', 'x', 'X', ':'])?;
    let a = a.trim().parse::<f32>().ok()?;
    let b = b.trim().parse::<f32>().ok()?;
    (a.is_finite() && b.is_finite()).then_some((a, b))
}

fn parse_max_rate_flag(raw: Option<&str>) -> (f32, bool) {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (2.0, false);
    };
    match s.to_ascii_lowercase().as_str() {
        "1x1" | "0" => (0.0, false),
        "1x2" | "2x1" | "1" | "aniso" => (1.0, false),
        "2x2" | "2" => (2.0, false),
        _ => (2.0, true),
    }
}

fn parse_skip_ps(raw: Option<&str>) -> (Vec<String>, Vec<String>) {
    let Some(s) = raw else {
        return (Vec::new(), Vec::new());
    };
    let mut good = Vec::new();
    let mut bad = Vec::new();
    for token in s.split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace()) {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
        if (6..=64).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let lower = hex.to_ascii_lowercase();
            if !good.contains(&lower) {
                good.push(lower);
            }
        } else {
            bad.push(t.to_owned());
        }
    }
    (good, bad)
}

/// Precomputed per-pipeline VRS metadata (1 byte, computed once in
/// `HostPipeline::build` when `LARP_VRS` is enabled).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PipelineInfo(u8);

/// Inputs describing a graphics or mesh pipeline for [`classify_pipeline`].
pub(crate) struct PipelineDesc<'a> {
    pub(crate) ps_hash: &'a str,
    pub(crate) ps_container: &'a [u8],
    pub(crate) ps_dxil: Option<&'a [u8]>,
    pub(crate) ps_buf_uav_writes: bool,
    pub(crate) ps_img_uav_writes: bool,
    pub(crate) ps_replaced: bool,
    pub(crate) num_rts: u32,
    pub(crate) samples: u32,
    pub(crate) depth_write: bool,
    pub(crate) any_blend: bool,
    pub(crate) alpha_to_coverage: bool,
    pub(crate) conservative_raster: bool,
    pub(crate) forced_sample_count: bool,
    pub(crate) point_or_line: bool,
    pub(crate) quad_masked: bool,
    pub(crate) unsafe_rt_format: bool,
}

const PS_FLAG_BLOCKED: u8 = 1 << 0;
const PS_FLAG_DISCARD: u8 = 1 << 1;
const PS_FLAG_EARLY_DEPTH: u8 = 1 << 2;
const PS_FLAG_ATOMIC: u8 = 1 << 3;
const PS_FLAG_ATOMICS_CHECKED: u8 = 1 << 4;

static PS_CACHE: OnceLock<Mutex<HashMap<u64, u8>>> = OnceLock::new();

/// Static PSO gate for non-atomic `RWTexture2D` image-UAV pixel shaders (e.g.
/// opaque multi-RT terrain G-buffer virtual-texture feedback).
const fn image_uav_allowed_static(num_rts: u32, any_blend: bool, ps_replaced: bool, skip_image_store: bool) -> bool {
    !skip_image_store && !ps_replaced && num_rts >= 3 && !any_blend
}

/// Classifies a graphics/mesh pipeline once at host PSO creation time.
pub(crate) fn classify_pipeline(desc: &PipelineDesc<'_>) -> PipelineInfo {
    if !enabled() {
        return PipelineInfo::default();
    }
    let cfg = config();
    let static_ok = desc.num_rts > 0
        && desc.samples == 1
        && !desc.alpha_to_coverage
        && !desc.conservative_raster
        && !desc.forced_sample_count
        && !desc.point_or_line
        && !desc.quad_masked
        && !desc.unsafe_rt_format
        && !desc.ps_buf_uav_writes
        && (!desc.ps_img_uav_writes
            || image_uav_allowed_static(desc.num_rts, desc.any_blend, desc.ps_replaced, cfg.skip_image_store))
        && !cfg.matches_skip_ps(desc.ps_hash);
    if !static_ok {
        return PipelineInfo::default();
    }

    let container_flags = inspect_ps_container_cached(desc.ps_hash, desc.ps_container, desc.ps_img_uav_writes);
    if container_flags & (PS_FLAG_BLOCKED | PS_FLAG_ATOMIC) != 0 {
        return PipelineInfo::default();
    }
    if desc.ps_img_uav_writes
        && (container_flags & PS_FLAG_EARLY_DEPTH == 0 || container_flags & PS_FLAG_DISCARD != 0)
    {
        return PipelineInfo::default();
    }
    if desc.ps_dxil.is_none_or(dxil_blocks_vrs) {
        return PipelineInfo::default();
    }

    let mut bits = PI_ELIGIBLE;
    if container_flags & PS_FLAG_DISCARD != 0 {
        bits |= PI_DISCARD;
    }
    if desc.ps_img_uav_writes {
        bits |= PI_IMAGE_STORE;
    }
    if desc.depth_write {
        bits |= PI_DEPTH_WRITE;
    }
    if desc.any_blend {
        bits |= PI_BLEND;
    }
    PipelineInfo(bits)
}

fn inspect_ps_container_cached(hash: &str, container: &[u8], check_atomics: bool) -> u8 {
    let key = u64::from_str_radix(hash, 16).ok();
    if let Some(k) = key {
        let cache = PS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(&cached) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&k)
            && (!check_atomics || cached & (PS_FLAG_BLOCKED | PS_FLAG_ATOMICS_CHECKED) != 0)
        {
            return cached;
        }
    }
    let flags = inspect_ps_container(container, check_atomics);
    if let Some(k) = key {
        let cache = PS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(k)
            .and_modify(|v| *v |= flags)
            .or_insert(flags);
    }
    flags
}

/// Mirrors `crate::pipeline::store_flags`, but distinguishes non-atomic
/// `Mimg` `image_store*` from `image_atomic*`. Fails closed on decode errors,
/// unknown opcodes, non-scratch buffer/memory stores or atomics, and indirect jumps.
fn program_has_unsafe_atomic(program: &larp_shader::NativeProgram) -> bool {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf | Encoding::Smem | Encoding::Flat | Encoding::Global => {
                name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
            }
            Encoding::Mimg => name.is_none_or(|n| n.contains("atomic")),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

fn inspect_ps_container(container: &[u8], check_atomics: bool) -> u8 {
    let Some(programs) = Container::parse(container)
        .ok()
        .and_then(|c| native_programs(c.part(FourCC::DXIL)?.data).ok())
    else {
        return PS_FLAG_BLOCKED;
    };
    let mut saw_ps = false;
    let mut all_early_depth = true;
    let mut flags = 0u8;
    for program in &programs {
        if let (HwStage::Ps, StageIo::Ps { db_shader_control, .. }) = (program.stage, &program.io) {
            saw_ps = true;
            if db_shader_control & DB_UNSAFE_MASK != 0 {
                flags |= PS_FLAG_BLOCKED;
            }
            if db_shader_control & DB_KILL_ENABLE != 0 {
                flags |= PS_FLAG_DISCARD;
            }
            all_early_depth &=
                db_shader_control & DB_DEPTH_BEFORE_SHADER != 0 && db_shader_control & DB_UNSAFE_MASK == 0;
            if check_atomics && flags & (PS_FLAG_BLOCKED | PS_FLAG_ATOMIC) == 0 && program_has_unsafe_atomic(program) {
                flags |= PS_FLAG_ATOMIC;
            }
        }
    }
    if !saw_ps {
        flags |= PS_FLAG_BLOCKED;
    } else if all_early_depth {
        flags |= PS_FLAG_EARLY_DEPTH;
    }
    if check_atomics {
        flags |= PS_FLAG_ATOMICS_CHECKED;
    }
    flags
}

fn read_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64(bytes: &[u8], off: usize) -> Option<u64> {
    let slice: [u8; 8] = bytes.get(off..off.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

fn signature_has_sysval(data: &[u8], match_fn: fn(u32) -> bool) -> bool {
    let Some(count) = read_u32(data, 0).map(|n| n as usize) else {
        return true;
    };
    let Some(base) = read_u32(data, 4).map(|n| n as usize) else {
        return true;
    };
    if count > 256 {
        return true;
    }
    for i in 0..count {
        let Some(row) = i.checked_mul(32).and_then(|o| base.checked_add(o)) else {
            return true;
        };
        let Some(sys_val) = read_u32(data, row + 12) else {
            return true;
        };
        if match_fn(sys_val) {
            return true;
        }
    }
    false
}

/// Checks a host DXIL container's `SFI0`, `OSG1`, and `ISG1` parts for outputs
/// or features incompatible with coarse VRS (`SV_Depth*`, `SV_Coverage`,
/// `SV_StencilRef`, `SV_InnerCoverage`, `SV_SampleIndex`, ROVs, 64-bit atomics).
/// Fails closed if the container is malformed.
fn dxil_blocks_vrs(dxil: &[u8]) -> bool {
    let Ok(container) = Container::parse(dxil) else {
        return true;
    };
    if let Some(sfi0) = container.part(FourCC::SFI0) {
        let Some(features) = read_u64(sfi0.data, 0) else {
            return true;
        };
        if features & SFI_UNSAFE_MASK != 0 {
            return true;
        }
    }
    // `D3D_NAME_*` values (`larp_shader::emit::container::SigElement::system_value`):
    // 65 = DEPTH, 66 = COVERAGE, 67 = DEPTH_GREATER_EQUAL, 68 = DEPTH_LESS_EQUAL,
    // 69 = STENCIL_REF, 70 = INNER_COVERAGE.
    if let Some(osg1) = container.part(FourCC::OSG1)
        && signature_has_sysval(osg1.data, |sv| matches!(sv, 65..=70))
    {
        return true;
    }
    // 10 = SAMPLE_INDEX, 66 = COVERAGE, 70 = INNER_COVERAGE.
    if let Some(isg1) = container.part(FourCC::ISG1)
        && signature_has_sysval(isg1.data, |sv| matches!(sv, 10 | 66 | 70))
    {
        return true;
    }
    false
}

/// Cached render-target & depth summary computed once per `OMSetRenderTargets`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TargetInfo {
    width: u32,
    height: u32,
    flags: u8,
}

impl TargetInfo {
    #[inline]
    pub(crate) fn may_be_eligible(self) -> bool {
        const ALL: u8 = TI_HAS_RT | TI_SAMPLES_OK | TI_DIM_OK | TI_SIZE_OK;
        self.flags == ALL && enabled() && config().size_eligible(self.width, self.height)
    }
}

/// Incremental builder used by `draw::State::targets_viewed` (no-op when off).
pub(crate) struct TargetBuilder {
    active: bool,
    width: u32,
    height: u32,
    live_rts: u8,
    samples_ok: bool,
    dim_ok: bool,
    size_ok: bool,
}

impl TargetBuilder {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            active: enabled(),
            width: 0,
            height: 0,
            live_rts: 0,
            samples_ok: true,
            dim_ok: true,
            size_ok: true,
        }
    }

    pub(crate) fn push_rt(&mut self, texture: &ID3D12Resource, view: Option<&D3D12_RENDER_TARGET_VIEW_DESC>) {
        if !self.active {
            return;
        }
        // SAFETY: live host render-target texture.
        let desc = unsafe { texture.GetDesc() };
        if desc.SampleDesc.Count != 1 {
            self.samples_ok = false;
        }
        let mip = match view {
            Some(v) => match v.ViewDimension {
                D3D12_RTV_DIMENSION_TEXTURE2D | D3D12_RTV_DIMENSION_UNKNOWN => {
                    if v.ViewDimension == D3D12_RTV_DIMENSION_TEXTURE2D {
                        // SAFETY: discriminant checked as TEXTURE2D.
                        unsafe { v.Anonymous.Texture2D.MipSlice }
                    } else {
                        0
                    }
                }
                // SAFETY: discriminant checked as TEXTURE2DARRAY.
                D3D12_RTV_DIMENSION_TEXTURE2DARRAY => unsafe { v.Anonymous.Texture2DArray.MipSlice },
                // SAFETY: discriminant checked as TEXTURE3D.
                D3D12_RTV_DIMENSION_TEXTURE3D => unsafe { v.Anonymous.Texture3D.MipSlice },
                D3D12_RTV_DIMENSION_TEXTURE2DMS | D3D12_RTV_DIMENSION_TEXTURE2DMSARRAY => {
                    self.samples_ok = false;
                    0
                }
                _ => {
                    self.dim_ok = false;
                    0
                }
            },
            None => {
                if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                    && desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE3D
                {
                    self.dim_ok = false;
                }
                0
            }
        };
        let shift = mip.min(31);
        let w = (desc.Width >> shift).max(1).min(u64::from(u32::MAX)) as u32;
        let h = (desc.Height >> shift).max(1);
        if self.live_rts == 0 {
            self.width = w;
            self.height = h;
        } else if self.width != w || self.height != h {
            self.size_ok = false;
        }
        self.live_rts = self.live_rts.saturating_add(1);
    }

    pub(crate) fn set_depth(&mut self, texture: &ID3D12Resource, view: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) {
        if !self.active {
            return;
        }
        // SAFETY: live host depth-stencil texture.
        let desc = unsafe { texture.GetDesc() };
        if desc.SampleDesc.Count != 1 {
            self.samples_ok = false;
        }
        if let Some(v) = view
            && matches!(
                v.ViewDimension,
                D3D12_DSV_DIMENSION_TEXTURE2DMS | D3D12_DSV_DIMENSION_TEXTURE2DMSARRAY
            )
        {
            self.samples_ok = false;
        }
    }

    #[inline]
    pub(crate) fn finish(self) -> TargetInfo {
        if !self.active || self.live_rts == 0 {
            return TargetInfo::default();
        }
        let mut flags = TI_HAS_RT;
        if self.samples_ok {
            flags |= TI_SAMPLES_OK;
        }
        if self.dim_ok {
            flags |= TI_DIM_OK;
        }
        if self.size_ok {
            flags |= TI_SIZE_OK;
        }
        TargetInfo {
            width: self.width,
            height: self.height,
            flags,
        }
    }
}

#[inline]
fn pack_size(w: u32, h: u32) -> u64 {
    (u64::from(w) << 32) | u64::from(h)
}

#[derive(Clone, Copy, Debug)]
enum ViewportCheck {
    None,
    Single { x: f32, y: f32, w: f32, h: f32 },
    Multiple,
}

fn viewport_eligible(vp: ViewportCheck, cfg: &Config, target: (u32, u32), tier2: bool) -> bool {
    match vp {
        ViewportCheck::None => true,
        ViewportCheck::Multiple => false,
        ViewportCheck::Single { x, y, w, h } => {
            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                return false;
            }
            if w < cfg.min_res.0 as f32 || h < cfg.min_res.1 as f32 {
                return false;
            }
            if tier2 && (x != 0.0 || y != 0.0 || w != target.0 as f32 || h != target.1 as f32) {
                return false;
            }
            true
        }
    }
}

fn pipeline_eligible(pipe: PipelineInfo, cfg: &Config, quad_masked: bool) -> bool {
    if quad_masked || pipe.0 & PI_ELIGIBLE == 0 {
        return false;
    }
    if cfg.skip_discard && pipe.0 & PI_DISCARD != 0 {
        return false;
    }
    if cfg.skip_image_store && pipe.0 & PI_IMAGE_STORE != 0 {
        return false;
    }
    match cfg.filter {
        PassFilter::All => true,
        PassFilter::Lighting => pipe.0 & PI_DEPTH_WRITE == 0,
        PassFilter::Alpha => pipe.0 & PI_BLEND != 0,
    }
}

/// Marks `list`'s tracked VRS state unknown after a foreign SDK pass so the next
/// draw or [`reset`] re-emits `1x1` / `None`.
#[inline]
pub(crate) fn invalidate(list: &HostList) {
    if !enabled() || list.compute {
        return;
    }
    list.vrs_state.store(STATE_DIRTY, Ordering::Relaxed);
    list.vrs_image.store(0, Ordering::Relaxed);
    list.vrs_size.store(0, Ordering::Relaxed);
}

/// Resets shading rate on `list` to `1x1` and unbinds any active or parked
/// Tier 2 image if `list` currently holds non-default, parked-image, or
/// unknown VRS state.
#[inline]
pub(crate) fn reset(list: &HostList) {
    if !enabled() || list.compute {
        return;
    }
    let state = list.vrs_state.load(Ordering::Relaxed);
    let img = list.vrs_image.load(Ordering::Relaxed);
    if state == STATE_DEFAULT && img == 0 {
        return;
    }
    reset_slow(list, state, img);
}

#[cold]
fn reset_slow(list: &HostList, state: u8, img: usize) {
    let Some(h) = host() else {
        list.vrs_state.store(STATE_DEFAULT, Ordering::Relaxed);
        list.vrs_image.store(0, Ordering::Relaxed);
        list.vrs_size.store(0, Ordering::Relaxed);
        return;
    };
    let caps = h.vrs();
    if caps.tier >= 1 {
        // SAFETY: open DIRECT `ID3D12GraphicsCommandList7` (inherits List5);
        // `None` combiners are valid on both Tier 1 and Tier 2. When `state`
        // is already `STATE_DEFAULT` (soft-paused), only the parked Tier 2
        // image needs unbinding; `STATE_DIRTY` always re-emits both.
        unsafe {
            if state != STATE_DEFAULT {
                list.list7.RSSetShadingRate(D3D12_SHADING_RATE_1X1, None);
            }
            if caps.tier >= 2 && (img != 0 || state == STATE_DIRTY) {
                list.list7.RSSetShadingRateImage(None::<&ID3D12Resource>);
            }
        }
    }
    list.vrs_state.store(STATE_DEFAULT, Ordering::Relaxed);
    list.vrs_image.store(0, Ordering::Relaxed);
    list.vrs_size.store(0, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResetAction {
    /// Already at `1x1` (either no image bound, or same-size image parked in Tier 2).
    Noop,
    /// Switch combiners to `1x1` (`None`), keeping the same-size Tier 2 image parked.
    SoftPause,
    /// Full reset: `1x1` (`None`) and unbind any Tier 2 image (clearing `vrs_image`/`vrs_size`).
    Full,
}

const fn plan_draw_reset(
    tier2: bool,
    target_ok: bool,
    cur_state: u8,
    cur_img: usize,
    cur_size: u64,
    want_size: u64,
) -> ResetAction {
    if cur_state == STATE_DEFAULT && cur_img == 0 {
        return ResetAction::Noop;
    }
    if tier2 && target_ok && cur_img != 0 && cur_size == want_size && want_size != 0 {
        return match cur_state {
            STATE_DEFAULT => ResetAction::Noop,
            STATE_IMAGE => ResetAction::SoftPause,
            _ => ResetAction::Full,
        };
    }
    ResetAction::Full
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier2Action {
    /// Matching pinned SRI is already bound with `[PASSTHROUGH, OVERRIDE]` combiners.
    Keep,
    /// Matching pinned SRI is already parked (soft-paused at `1x1`); re-enable combiners only.
    ReenableCombiners,
    /// Global SRI does not currently match `want_size`; skip `SRI` mutex and full-reset.
    SizeMismatch,
    /// Acquire `SRI` mutex via `current_sri` to bind (or reset if missing).
    SlowLookup,
}

const fn plan_tier2(
    cur_state: u8,
    cur_img: usize,
    cur_size: u64,
    want_size: u64,
    pub_ptr: usize,
    pub_size: u64,
) -> Tier2Action {
    if cur_img != 0 && cur_size == want_size && cur_img == pub_ptr {
        match cur_state {
            STATE_IMAGE => return Tier2Action::Keep,
            STATE_DEFAULT => return Tier2Action::ReenableCombiners,
            _ => {}
        }
    }
    if pub_size != want_size {
        return Tier2Action::SizeMismatch;
    }
    Tier2Action::SlowLookup
}

fn note_first_apply(mode: &'static str, w: u32, h: u32) {
    static FIRST: Once = Once::new();
    FIRST.call_once(|| {
        tracing::info!(mode, target = format_args!("{w}x{h}"), "vrs: first coarse draw recorded");
    });
}

fn warn_unsupported(cfg: &Config, caps: Caps) {
    static WARNED: Once = Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            requested = cfg.mode.label(),
            tier = caps.tier,
            tile_size = caps.tile_size,
            "vrs: requested mode unsupported by host adapter; staying at 1x1"
        );
    });
}

/// Applies the configured Tier 1 or Tier 2 VRS state on `list` right before a
/// title graphics draw, mesh dispatch, or indirect graphics draw, or resets to
/// `1x1` (`None`) when any safety gate fails.
pub(crate) fn apply(
    list: &HostList,
    target: TargetInfo,
    viewports: &[D3D12_VIEWPORT],
    pipe: PipelineInfo,
    quad_masked: bool,
) {
    if !enabled() || list.compute {
        return;
    }
    let cfg = config();
    let vp = match viewports {
        [] => ViewportCheck::None,
        [v] => ViewportCheck::Single {
            x: v.TopLeftX,
            y: v.TopLeftY,
            w: v.Width,
            h: v.Height,
        },
        _ => ViewportCheck::Multiple,
    };
    let tier2 = cfg.mode.uses_image();
    let target_ok = target.may_be_eligible();
    let want_size = if target_ok {
        pack_size(target.width, target.height)
    } else {
        0
    };
    if !target_ok
        || !pipeline_eligible(pipe, cfg, quad_masked)
        || !viewport_eligible(vp, cfg, (target.width, target.height), tier2)
    {
        let cur_state = list.vrs_state.load(Ordering::Relaxed);
        let cur_img = list.vrs_image.load(Ordering::Relaxed);
        let cur_size = list.vrs_size.load(Ordering::Relaxed);
        match plan_draw_reset(tier2, target_ok, cur_state, cur_img, cur_size, want_size) {
            ResetAction::Noop => {}
            ResetAction::SoftPause => {
                // SAFETY: open DIRECT list inheriting List5; `STATE_IMAGE` is
                // entered only on Tier 2 hardware, and `None` combiners select
                // `1x1` passthrough so the parked same-size image is ignored.
                unsafe {
                    list.list7.RSSetShadingRate(D3D12_SHADING_RATE_1X1, None);
                }
                list.vrs_state.store(STATE_DEFAULT, Ordering::Relaxed);
            }
            ResetAction::Full => reset_slow(list, cur_state, cur_img),
        }
        return;
    }

    let Some(h) = host() else {
        return;
    };
    let caps = h.vrs();

    if let Some((rate, tag)) = cfg.mode.tier1_rate() {
        if caps.tier < 1 {
            warn_unsupported(cfg, caps);
            reset(list);
            return;
        }
        let cur_state = list.vrs_state.load(Ordering::Relaxed);
        let cur_img = list.vrs_image.load(Ordering::Relaxed);
        if cur_state == tag && cur_img == 0 {
            return;
        }
        // SAFETY: open DIRECT list inheriting List5; Tier 1 requires `None` combiners.
        unsafe {
            if caps.tier >= 2 && (cur_img != 0 || cur_state == STATE_DIRTY) {
                list.list7.RSSetShadingRateImage(None::<&ID3D12Resource>);
            }
            list.list7.RSSetShadingRate(rate, None);
        }
        list.vrs_state.store(tag, Ordering::Relaxed);
        list.vrs_image.store(0, Ordering::Relaxed);
        list.vrs_size.store(0, Ordering::Relaxed);
        note_first_apply(cfg.mode.label(), target.width, target.height);
        return;
    }

    // Tier 2 screen-space shading-rate image (`adaptive` or `foveated`).
    if caps.tier < 2 || caps.tile_size != TILE_SIZE {
        warn_unsupported(cfg, caps);
        reset(list);
        return;
    }

    // Lock-free fast path: `list.vrs_image` is pinned for the lifetime of this
    // recording via `list.keep` (no ABA while open), and `list.vrs_size` is
    // per-list (written only alongside `list.vrs_image`), eliminating any torn
    // cross-thread `(ptr, size)` read during resolution changes. `SRI_LAST_SIZE`
    // is used strictly as a negative-reject guard so non-matching sub-res RTs
    // (and frame-0 draws before the first upscale) never acquire `SRI`.
    let cur_state = list.vrs_state.load(Ordering::Relaxed);
    let cur_img = list.vrs_image.load(Ordering::Relaxed);
    let cur_size = list.vrs_size.load(Ordering::Relaxed);
    let pub_ptr = SRI_CURRENT_PTR.load(Ordering::Acquire);
    let pub_size = SRI_LAST_SIZE.load(Ordering::Acquire);
    match plan_tier2(cur_state, cur_img, cur_size, want_size, pub_ptr, pub_size) {
        Tier2Action::Keep => return,
        Tier2Action::ReenableCombiners => {
            // SAFETY: open DIRECT list inheriting List5 on Tier 2 hardware;
            // `cur_img` is already bound and pinned on `list` in
            // `D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE` for `want_size`
            // (soft-paused at `1x1` via `RSSetShadingRate(1x1, None)`).
            unsafe {
                list.list7
                    .RSSetShadingRate(D3D12_SHADING_RATE_1X1, Some(COMBINERS_IMAGE.as_ptr()));
            }
            list.vrs_state.store(STATE_IMAGE, Ordering::Relaxed);
            return;
        }
        Tier2Action::SizeMismatch => {
            if cur_state != STATE_DEFAULT || cur_img != 0 {
                reset_slow(list, cur_state, cur_img);
            }
            return;
        }
        Tier2Action::SlowLookup => {}
    }

    // Exact render-resolution match guarantees D3D12 tile coverage AND 1:1
    // spatial alignment (half-res passes and cubemaps stay 1x1).
    let Some(sri) = current_sri(target.width, target.height) else {
        reset(list);
        return;
    };
    let want_ptr = sri.resource.as_raw() as usize;
    list.keep(&sri.resource);
    // SAFETY: open DIRECT list inheriting List5 on Tier 2 hardware; `sri.resource`
    // is pinned on `list` in `D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE` with exact
    // `div_ceil(W, 16) x div_ceil(H, 16)` `R8_UINT` dimensions.
    unsafe {
        if cur_img != want_ptr || cur_state == STATE_DIRTY {
            list.list7.RSSetShadingRateImage(&sri.resource);
        }
        if cur_state != STATE_IMAGE {
            list.list7
                .RSSetShadingRate(D3D12_SHADING_RATE_1X1, Some(COMBINERS_IMAGE.as_ptr()));
        }
    }
    list.vrs_state.store(STATE_IMAGE, Ordering::Relaxed);
    list.vrs_image.store(want_ptr, Ordering::Relaxed);
    list.vrs_size.store(want_size, Ordering::Relaxed);
    note_first_apply(cfg.mode.label(), target.width, target.height);
}

/// Resets VRS to `1x1` (`None`) before an upscaler (FSR/XeSS/DLSS) dispatches,
/// and in Tier 2 `adaptive`/`foveated` mode updates the `R8_UINT` shading-rate
/// image for the next frame while `color` and optional `depth` are already in
/// their enhanced-barrier `NON_PIXEL_SHADER_RESOURCE` state.
pub(crate) fn before_upscale(
    list: &HostList,
    state: &mut crate::draw::State,
    color: &ID3D12Resource,
    depth: Option<&ID3D12Resource>,
    render: [u32; 2],
    hdr: bool,
    depth_inverted: bool,
) {
    if !enabled() || list.compute {
        return;
    }
    reset(list);
    let cfg = config();
    if !cfg.mode.uses_image() || render[0] == 0 || render[1] == 0 {
        return;
    }
    if !cfg.size_eligible(render[0], render[1]) {
        static SKIPPED_RES: Once = Once::new();
        SKIPPED_RES.call_once(|| {
            tracing::info!(
                render = format_args!("{}x{}", render[0], render[1]),
                max_res = format_args!("{}x{}", cfg.max_res.0, cfg.max_res.1),
                "vrs: upscaler render size outside LARP_VRS_MAX_RES; set LARP_VRS_POST=1 or LARP_VRS_MAX_RES to enable Tier 2 VRS here"
            );
        });
        return;
    }
    let Some(h) = host() else {
        return;
    };
    let caps = h.vrs();
    if caps.tier < 2 || caps.tile_size != TILE_SIZE {
        warn_unsupported(cfg, caps);
        return;
    }
    let Some(pass) = pass(&h.device, cfg) else {
        return;
    };

    let color_view = (cfg.mode == RateMode::Adaptive)
        .then(|| compatible_color_srv(color, render))
        .flatten();
    let depth_view = (color_view.is_some() && cfg.use_depth && depth_inverted)
        .then(|| depth.and_then(|d| compatible_depth_srv(d, render).map(|fmt| (d, fmt))))
        .flatten();

    let (kernel_kind, kernel, input_srgb) = match cfg.mode {
        RateMode::Adaptive => {
            if let (Some((_, is_srgb)), Some(_), Some(k)) = (color_view, depth_view, pass.adaptive_depth.as_ref()) {
                (KernelKind::AdaptiveDepth, k, !hdr && !is_srgb)
            } else if let (Some((_, is_srgb)), Some(k)) = (color_view, pass.adaptive.as_ref()) {
                (KernelKind::Adaptive, k, !hdr && !is_srgb)
            } else if let Some(k) = pass.foveated.as_ref() {
                static FALLBACK: Once = Once::new();
                FALLBACK.call_once(|| {
                    tracing::warn!(
                        color_ok = color_view.is_some(),
                        has_adaptive_pso = pass.adaptive.is_some() || pass.adaptive_depth.is_some(),
                        "vrs: adaptive Tier 2 kernel unavailable; falling back to foveated"
                    );
                });
                (KernelKind::Foveated, k, false)
            } else {
                warn_no_shaders();
                return;
            }
        }
        RateMode::Foveated => match pass.foveated.as_ref() {
            Some(k) => (KernelKind::Foveated, k, false),
            None => {
                warn_no_shaders();
                return;
            }
        },
        _ => return,
    };

    let Some(sri) = ensure_sri(&h.device, render[0], render[1]) else {
        return;
    };
    if kernel_kind == KernelKind::Foveated && sri.foveated_ready.load(Ordering::Acquire) {
        return;
    }

    // Flush queued title enhanced barriers so `color`/`depth` are guaranteed in
    // `NON_PIXEL_SHADER_RESOURCE` before our compute dispatch reads them.
    list.flush_pending_barriers();
    list.keep(&sri.resource);
    if kernel_kind != KernelKind::Foveated {
        list.keep(color);
    }
    if let Some((d, _)) = depth_view.filter(|_| kernel_kind == KernelKind::AdaptiveDepth) {
        list.keep(d);
    }

    let slot = (pass.next.fetch_add(1, Ordering::Relaxed) % RING_SLOTS) * RING_STRIDE;
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R8_UINT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    };
    let params = Params {
        width: render[0],
        height: render[1],
        thresh_low: cfg.thresh_low,
        thresh_high: cfg.thresh_high,
        fovea_inner: cfg.fovea_inner,
        fovea_outer: cfg.fovea_outer,
        max_rate_flag: cfg.max_rate_flag,
        flags: cfg.shader_flags(input_srgb),
    };

    crate::cardzones::own(list, "layer: VRS shading-rate image");
    list.note_gpu_work();
    let l = &list.list;
    // SAFETY: `list` is an open DIRECT list; `pass` owns its shader-visible heap,
    // root signatures and PSOs for `'static`; `sri.resource` is a private legacy
    // texture resting in `D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE` and pinned on
    // `list`; `color`/`depth` are pinned and readable in compute shader state.
    unsafe {
        h.device
            .CreateUnorderedAccessView(&sri.resource, None::<&ID3D12Resource>, Some(&uav_desc), pass.cpu(slot));
        crate::shows::wrote(pass.cpu(slot), Some(&sri.resource), "as VRS shading-rate image UAV");

        if let Some((color_fmt, _)) = color_view.filter(|_| kernel_kind != KernelKind::Foveated) {
            let srv = tex2d_srv(color_fmt);
            h.device.CreateShaderResourceView(color, Some(&srv), pass.cpu(slot + 1));
            crate::shows::wrote(pass.cpu(slot + 1), Some(color), "as VRS color SRV");
        }
        if let Some((depth_res, depth_fmt)) = depth_view.filter(|_| kernel_kind == KernelKind::AdaptiveDepth) {
            let srv = tex2d_srv(depth_fmt);
            h.device.CreateShaderResourceView(depth_res, Some(&srv), pass.cpu(slot + 2));
            crate::shows::wrote(pass.cpu(slot + 2), Some(depth_res), "as VRS depth SRV");
        }

        l.ResourceBarrier(&[crate::host::transition(
            &sri.resource,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&kernel.root);
        l.SetPipelineState(&kernel.pso);
        l.SetComputeRoot32BitConstants(0, 8, std::ptr::from_ref(&params).cast(), 0);
        l.SetComputeRootDescriptorTable(1, pass.gpu(slot));
        match kernel_kind {
            KernelKind::Foveated => {
                l.Dispatch(sri.tiles_w.div_ceil(8), sri.tiles_h.div_ceil(4), 1);
            }
            KernelKind::Adaptive => {
                l.SetComputeRootDescriptorTable(2, pass.gpu(slot + 1));
                l.Dispatch(sri.tiles_w, sri.tiles_h, 1);
            }
            KernelKind::AdaptiveDepth => {
                l.SetComputeRootDescriptorTable(2, pass.gpu(slot + 1));
                l.SetComputeRootDescriptorTable(3, pass.gpu(slot + 2));
                l.Dispatch(sri.tiles_w, sri.tiles_h, 1);
            }
        }
        l.ResourceBarrier(&[crate::host::transition(
            &sri.resource,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
        )]);
    }

    sri.foveated_ready
        .store(kernel_kind == KernelKind::Foveated, Ordering::Release);
    state.after_foreign(list);

    static FIRST_GEN: Once = Once::new();
    FIRST_GEN.call_once(|| {
        tracing::info!(
            kernel = kernel_kind.label(),
            render = format_args!("{}x{}", sri.render_w, sri.render_h),
            tiles = format_args!("{}x{}", sri.tiles_w, sri.tiles_h),
            "vrs: first Tier 2 shading-rate image dispatched"
        );
    });
}

fn tex2d_srv(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    }
}

/// Maps a backing color resource format to `(srv_format, is_srgb_view)`.
fn color_srv_format(fmt: DXGI_FORMAT) -> Option<(DXGI_FORMAT, bool)> {
    match fmt {
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            Some((DXGI_FORMAT_R16G16B16A16_FLOAT, false))
        }
        DXGI_FORMAT_R11G11B10_FLOAT => Some((DXGI_FORMAT_R11G11B10_FLOAT, false)),
        DXGI_FORMAT_R32G32B32A32_FLOAT | DXGI_FORMAT_R32G32B32A32_TYPELESS => {
            Some((DXGI_FORMAT_R32G32B32A32_FLOAT, false))
        }
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS => Some((DXGI_FORMAT_R8G8B8A8_UNORM, false)),
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => Some((DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, true)),
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_TYPELESS => Some((DXGI_FORMAT_B8G8R8A8_UNORM, false)),
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => Some((DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, true)),
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
            Some((DXGI_FORMAT_R10G10B10A2_UNORM, false))
        }
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => Some((DXGI_FORMAT_R9G9B9E5_SHAREDEXP, false)),
        _ => None,
    }
}

fn depth_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => {
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        }
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS),
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        _ => None,
    }
}

fn compatible_color_srv(res: &ID3D12Resource, render: [u32; 2]) -> Option<(DXGI_FORMAT, bool)> {
    // SAFETY: live host resource.
    let desc = unsafe { res.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.Width < u64::from(render[0])
        || desc.Height < render[1]
        || desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0
    {
        return None;
    }
    color_srv_format(desc.Format)
}

fn compatible_depth_srv(res: &ID3D12Resource, render: [u32; 2]) -> Option<DXGI_FORMAT> {
    // SAFETY: live host resource.
    let desc = unsafe { res.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.Width < u64::from(render[0])
        || desc.Height < render[1]
        || desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0
    {
        return None;
    }
    depth_srv_format(desc.Format)
}

/// Shared 32-byte root-constant block (`b0`) for `vrs_adaptive.hlsl` and
/// `vrs_foveated.hlsl`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Params {
    width: u32,
    height: u32,
    thresh_low: f32,
    thresh_high: f32,
    fovea_inner: f32,
    fovea_outer: f32,
    max_rate_flag: f32,
    flags: u32,
}
const _: () = assert!(size_of::<Params>() == 32);

#[derive(Clone, Copy, PartialEq, Eq)]
enum KernelKind {
    AdaptiveDepth,
    Adaptive,
    Foveated,
}

impl KernelKind {
    const fn label(self) -> &'static str {
        match self {
            Self::AdaptiveDepth => "adaptive_depth",
            Self::Adaptive => "adaptive",
            Self::Foveated => "foveated",
        }
    }
}

struct Kernel {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu_start: usize,
    gpu_start: u64,
    step: u32,
    next: AtomicU32,
    adaptive: Option<Kernel>,
    adaptive_depth: Option<Kernel>,
    foveated: Option<Kernel>,
}

// SAFETY: D3D12 root signatures, pipeline states, and descriptor heaps are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above; descriptor slot allocation uses an atomic ring counter.
unsafe impl Sync for Pass {}

impl Pass {
    fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu_start + (index * self.step) as usize,
        }
    }

    fn gpu(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu_start + u64::from(index * self.step),
        }
    }
}

fn load_dxil(cfg: &Config, file: &str, embedded: &'static [u8]) -> Cow<'static, [u8]> {
    if let Some(dir) = cfg.shader_dir.as_ref() {
        let path = dir.join(file);
        if path.is_file() {
            match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() => {
                    tracing::info!(path = %path.display(), bytes = bytes.len(), "vrs: loaded external Tier 2 DXIL");
                    return Cow::Owned(bytes);
                }
                Ok(_) => tracing::warn!(path = %path.display(), "vrs: external DXIL is empty; using embedded"),
                Err(error) => tracing::warn!(%error, path = %path.display(), "vrs: failed to read external DXIL; using embedded"),
            }
        }
    }
    Cow::Borrowed(embedded)
}

fn build_kernel(device: &ID3D12Device, label: &str, bytes: &[u8]) -> Option<Kernel> {
    if bytes.is_empty() {
        return None;
    }
    // SAFETY: root signature is embedded in the DXC-compiled DXIL blob (`RTS0`).
    let root: ID3D12RootSignature = match unsafe { device.CreateRootSignature(0, bytes) } {
        Ok(r) => r,
        Err(error) => {
            tracing::warn!(%error, kernel = label, "vrs: CreateRootSignature failed");
            return None;
        }
    };
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        },
        ..Default::default()
    };
    // SAFETY: `desc` holds a cloned root signature and valid DXIL slice for the call.
    let made = unsafe { device.CreateComputePipelineState(&desc) };
    drop(ManuallyDrop::into_inner(desc.pRootSignature));
    match made {
        Ok(pso) => Some(Kernel { root, pso }),
        Err(error) => {
            tracing::warn!(%error, kernel = label, "vrs: CreateComputePipelineState failed");
            None
        }
    }
}

fn make_pass(device: &ID3D12Device, cfg: &Config) -> Option<Pass> {
    let adaptive_bytes = load_dxil(cfg, "vrs_adaptive.dxil", EMBED_ADAPTIVE);
    let adaptive_depth_bytes = load_dxil(cfg, "vrs_adaptive_depth.dxil", EMBED_ADAPTIVE_DEPTH);
    let foveated_bytes = load_dxil(cfg, "vrs_foveated.dxil", EMBED_FOVEATED);
    let adaptive = build_kernel(device, "adaptive", &adaptive_bytes);
    let adaptive_depth = build_kernel(device, "adaptive_depth", &adaptive_depth_bytes);
    let foveated = build_kernel(device, "foveated", &foveated_bytes);
    if adaptive.is_none() && adaptive_depth.is_none() && foveated.is_none() {
        warn_no_shaders();
        return None;
    }
    let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // SAFETY: plain shader-visible descriptor heap creation.
    let views: ID3D12DescriptorHeap = match unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: RING_VIEWS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
    } {
        Ok(h) => h,
        Err(error) => {
            tracing::warn!(%error, "vrs: failed to create shader-visible descriptor heap");
            return None;
        }
    };
    // SAFETY: newly created shader-visible descriptor heap.
    let (cpu_start, gpu_start, step) = unsafe {
        (
            views.GetCPUDescriptorHandleForHeapStart().ptr,
            views.GetGPUDescriptorHandleForHeapStart().ptr,
            device.GetDescriptorHandleIncrementSize(kind),
        )
    };
    Some(Pass {
        views,
        cpu_start,
        gpu_start,
        step,
        next: AtomicU32::new(0),
        adaptive,
        adaptive_depth,
        foveated,
    })
}

fn pass(device: &ID3D12Device, cfg: &Config) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| make_pass(device, cfg)).as_ref()
}

fn warn_no_shaders() {
    static WARNED: Once = Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            "vrs: Tier 2 DXIL shaders not available (add src/vrs_adaptive.hlsl / src/vrs_foveated.hlsl or set LARP_VRS_SHADER_DIR); staying at 1x1"
        );
    });
}

struct ShadingRateImage {
    resource: ID3D12Resource,
    render_w: u32,
    render_h: u32,
    tiles_w: u32,
    tiles_h: u32,
    foveated_ready: AtomicBool,
}

// SAFETY: `ID3D12Resource` is free-threaded; `foveated_ready` is atomic.
unsafe impl Send for ShadingRateImage {}
// SAFETY: as above.
unsafe impl Sync for ShadingRateImage {}

static SRI: Mutex<Option<Arc<ShadingRateImage>>> = Mutex::new(None);
static SRI_CURRENT_PTR: AtomicUsize = AtomicUsize::new(0);
/// Packed `(render_w << 32) | render_h` of `SRI` (`0` when `None`), updated
/// under `SRI` lock whenever `SRI` is created, resized, or cleared.
/// Used strictly as a negative-reject guard before `current_sri()`; positive
/// fast-path hits check only per-list `list.vrs_size` and `SRI_CURRENT_PTR`.
static SRI_LAST_SIZE: AtomicU64 = AtomicU64::new(0);

fn current_sri(w: u32, h: u32) -> Option<Arc<ShadingRateImage>> {
    let guard = SRI.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .filter(|s| s.render_w == w && s.render_h == h)
        .cloned()
}

fn ensure_sri(device: &ID3D12Device, render_w: u32, render_h: u32) -> Option<Arc<ShadingRateImage>> {
    if let Some(existing) = current_sri(render_w, render_h) {
        return Some(existing);
    }
    let tiles_w = render_w.div_ceil(TILE_SIZE).max(1);
    let tiles_h = render_h.div_ceil(TILE_SIZE).max(1);
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(tiles_w),
        Height: tiles_h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8_UINT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain default-heap `R8_UINT` texture without `CREATE_NOT_ZEROED`,
    // so initial texels are zero (`D3D12_SHADING_RATE_1X1`) in resting state
    // `D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE`.
    let res = unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
            None,
            &mut made,
        )
    };
    let resource = match (res, made) {
        (Ok(()), Some(r)) => r,
        (err, _) => {
            tracing::warn!(
                ?err,
                tiles = format_args!("{tiles_w}x{tiles_h}"),
                "vrs: failed to create R8_UINT shading-rate image"
            );
            return None;
        }
    };
    crate::hostmem::committed(crate::hostmem::Pool::Bind, &heap, &resource);
    crate::host::name(&resource, || format!("vrs shading-rate image {tiles_w}x{tiles_h}"));
    let fresh = Arc::new(ShadingRateImage {
        resource,
        render_w,
        render_h,
        tiles_w,
        tiles_h,
        foveated_ready: AtomicBool::new(false),
    });
    let replaced = {
        let mut guard = SRI.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard
            .as_ref()
            .filter(|s| s.render_w == render_w && s.render_h == render_h)
            .cloned()
        {
            drop(guard);
            drop(fresh);
            return Some(existing);
        }
        let prev = guard.replace(Arc::clone(&fresh));
        SRI_CURRENT_PTR.store(fresh.resource.as_raw() as usize, Ordering::Release);
        SRI_LAST_SIZE.store(pack_size(render_w, render_h), Ordering::Release);
        prev
    };
    // Old image drops outside the mutex; any open/in-flight `HostList` still
    // keeps its own COM reference via `list.keep(&sri.resource)`.
    drop(replaced);
    tracing::info!(
        render = format_args!("{render_w}x{render_h}"),
        tiles = format_args!("{tiles_w}x{tiles_h}"),
        bytes = u64::from(tiles_w) * u64::from(tiles_h),
        "vrs: created Tier 2 shading-rate image"
    );
    Some(fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> Config {
        Config {
            mode: RateMode::Rate2x2,
            filter: PassFilter::All,
            allow_post: false,
            allow_4k: false,
            max_res: DEFAULT_MAX_RES,
            min_res: DEFAULT_MIN_RES,
            skip_discard: true,
            skip_image_store: false,
            skip_ps: vec!["7c649c42".to_owned(), "d9fcb8a4425fc59b".to_owned()],
            thresh_low: 0.035,
            thresh_high: 0.115,
            fovea_inner: 0.45,
            fovea_outer: 1.05,
            max_rate_flag: 2.0,
            use_depth: true,
            lock_center: false,
            no_halo: false,
            shader_dir: None,
        }
    }

    fn make_dxbc(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"DXBC");
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        let size_pos = out.len();
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        let mut offset = 32 + 4 * parts.len() as u32;
        for (_, data) in parts {
            out.extend_from_slice(&offset.to_le_bytes());
            offset += 8 + data.len() as u32;
        }
        for (tag, data) in parts {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        }
        let total = out.len() as u32;
        out[size_pos..size_pos + 4].copy_from_slice(&total.to_le_bytes());
        out
    }

    fn make_sig(sysvals: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(sysvals.len() as u32).to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        for &sv in sysvals {
            let mut row = [0u32; 8];
            row[3] = sv;
            for w in row {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn parses_rate_modes_and_rejects_unknown() {
        assert_eq!(parse_rate_mode(None), (RateMode::Off, false));
        assert_eq!(parse_rate_mode(Some("")), (RateMode::Off, false));
        assert_eq!(parse_rate_mode(Some(" off ")), (RateMode::Off, false));
        assert_eq!(parse_rate_mode(Some("1x1")), (RateMode::Off, false));
        assert_eq!(parse_rate_mode(Some("1x2")), (RateMode::Rate1x2, false));
        assert_eq!(parse_rate_mode(Some("2X1")), (RateMode::Rate2x1, false));
        assert_eq!(parse_rate_mode(Some("2x2")), (RateMode::Rate2x2, false));
        assert_eq!(parse_rate_mode(Some("Adaptive")), (RateMode::Adaptive, false));
        assert_eq!(parse_rate_mode(Some("foveated")), (RateMode::Foveated, false));
        assert_eq!(parse_rate_mode(Some("4x4")), (RateMode::Off, true));
    }

    #[test]
    fn parses_filters_resolutions_and_max_rate_flag() {
        assert_eq!(parse_pass_filter(None), (PassFilter::All, false, false));
        assert_eq!(parse_pass_filter(Some("lighting")), (PassFilter::Lighting, false, false));
        assert_eq!(parse_pass_filter(Some("ALPHA")), (PassFilter::Alpha, false, false));
        assert_eq!(parse_pass_filter(Some("post")), (PassFilter::All, true, false));
        assert_eq!(parse_pass_filter(Some("bogus")), (PassFilter::All, false, true));

        assert_eq!(parse_res("1472x832"), Some((1472, 832)));
        assert_eq!(parse_res(" 1920 X 1080 "), Some((1920, 1080)));
        assert_eq!(parse_res("0x1080"), None);
        assert_eq!(parse_res("abc"), None);

        assert_eq!(parse_max_rate_flag(None), (2.0, false));
        assert_eq!(parse_max_rate_flag(Some("1x1")), (0.0, false));
        assert_eq!(parse_max_rate_flag(Some("1x2")), (1.0, false));
        assert_eq!(parse_max_rate_flag(Some("2x1")), (1.0, false));
        assert_eq!(parse_max_rate_flag(Some("2x2")), (2.0, false));
        assert_eq!(parse_max_rate_flag(Some("4x4")), (2.0, true));
    }

    #[test]
    fn parses_skip_ps_prefixes() {
        let (good, bad) = parse_skip_ps(Some("7C649C42, 0xd9fcb8a4425fc59b; 1234, zz999999, 7c649c42"));
        assert_eq!(good, vec!["7c649c42", "d9fcb8a4425fc59b"]);
        assert_eq!(bad, vec!["1234", "zz999999"]);
        let cfg = test_config();
        assert!(cfg.matches_skip_ps("7c649c422f6208e4"));
        assert!(cfg.matches_skip_ps("d9fcb8a4425fc59b"));
        assert!(!cfg.matches_skip_ps("6539386abadf88c7"));
    }

    #[test]
    fn size_eligibility_guards_hud_post_and_tiny() {
        let mut cfg = test_config();
        assert!(cfg.size_eligible(960, 544));
        assert!(cfg.size_eligible(1120, 624));
        assert!(cfg.size_eligible(1280, 720));
        assert!(cfg.size_eligible(1472, 832));
        assert!(!cfg.size_eligible(1, 1));
        assert!(!cfg.size_eligible(63, 64));
        assert!(!cfg.size_eligible(1920, 1080));
        assert!(!cfg.size_eligible(3840, 2160));

        cfg.allow_post = true;
        cfg.max_res = POST_MAX_RES;
        assert!(cfg.size_eligible(1920, 1080));
        assert!(!cfg.size_eligible(3840, 2160));

        cfg.max_res = HUD_4K_RES;
        cfg.allow_4k = false;
        assert!(!cfg.size_eligible(3840, 2160));
        cfg.allow_4k = true;
        assert!(cfg.size_eligible(3840, 2160));
    }

    #[test]
    fn pipeline_filter_and_discard_gates() {
        let mut cfg = test_config();
        let opaque = PipelineInfo(PI_ELIGIBLE | PI_DEPTH_WRITE);
        let discard = PipelineInfo(PI_ELIGIBLE | PI_DEPTH_WRITE | PI_DISCARD);
        let light = PipelineInfo(PI_ELIGIBLE);
        let alpha = PipelineInfo(PI_ELIGIBLE | PI_BLEND);
        let img_store = PipelineInfo(PI_ELIGIBLE | PI_DEPTH_WRITE | PI_IMAGE_STORE);

        assert!(pipeline_eligible(opaque, &cfg, false));
        assert!(!pipeline_eligible(opaque, &cfg, true));
        assert!(!pipeline_eligible(discard, &cfg, false));
        assert!(pipeline_eligible(light, &cfg, false));
        assert!(pipeline_eligible(alpha, &cfg, false));
        assert!(pipeline_eligible(img_store, &cfg, false));

        cfg.skip_image_store = true;
        assert!(!pipeline_eligible(img_store, &cfg, false));
        cfg.skip_image_store = false;

        cfg.skip_discard = false;
        assert!(pipeline_eligible(discard, &cfg, false));

        cfg.filter = PassFilter::Lighting;
        assert!(!pipeline_eligible(opaque, &cfg, false));
        assert!(pipeline_eligible(light, &cfg, false));
        assert!(pipeline_eligible(alpha, &cfg, false));

        cfg.filter = PassFilter::Alpha;
        assert!(!pipeline_eligible(light, &cfg, false));
        assert!(pipeline_eligible(alpha, &cfg, false));
    }

    #[test]
    fn dxil_inspection_detects_depth_coverage_sample_index_and_rov() {
        let clean = make_dxbc(&[
            (b"SFI0", &0u64.to_le_bytes()),
            (b"ISG1", &make_sig(&[1, 0])),
            (b"OSG1", &make_sig(&[64, 64])),
        ]);
        assert!(!dxil_blocks_vrs(&clean));

        for sv in [65u32, 66, 67, 68, 69, 70] {
            let bad_out = make_dxbc(&[(b"OSG1", &make_sig(&[64, sv]))]);
            assert!(dxil_blocks_vrs(&bad_out), "OSG1 sysval {sv} must block VRS");
        }
        for sv in [10u32, 66, 70] {
            let bad_in = make_dxbc(&[(b"ISG1", &make_sig(&[sv]))]);
            assert!(dxil_blocks_vrs(&bad_in), "ISG1 sysval {sv} must block VRS");
        }
        let rov = make_dxbc(&[(b"SFI0", &SFI_ROVS.to_le_bytes())]);
        assert!(dxil_blocks_vrs(&rov));
        assert!(dxil_blocks_vrs(b"not a dxbc"));
        assert!(image_uav_allowed_static(3, false, false, false));
        assert!(image_uav_allowed_static(6, false, false, false));
        assert!(!image_uav_allowed_static(2, false, false, false));
        assert!(!image_uav_allowed_static(3, true, false, false));
        assert!(!image_uav_allowed_static(3, false, true, false));
        assert!(!image_uav_allowed_static(3, false, false, true));
        assert_eq!(inspect_ps_container(b"not a dxbc", true) & PS_FLAG_BLOCKED, PS_FLAG_BLOCKED);
    }

    #[test]
    fn viewport_and_srv_format_checks() {
        let cfg = test_config();
        let target = (1120, 624);
        assert!(viewport_eligible(ViewportCheck::None, &cfg, target, true));
        assert!(!viewport_eligible(ViewportCheck::Multiple, &cfg, target, false));
        assert!(!viewport_eligible(
            ViewportCheck::Single { x: 0.0, y: 0.0, w: 32.0, h: 32.0 },
            &cfg,
            target,
            false
        ));
        assert!(viewport_eligible(
            ViewportCheck::Single { x: 16.0, y: 0.0, w: 128.0, h: 128.0 },
            &cfg,
            target,
            false
        ));
        assert!(!viewport_eligible(
            ViewportCheck::Single { x: 16.0, y: 0.0, w: 1120.0, h: 624.0 },
            &cfg,
            target,
            true
        ));
        assert!(!viewport_eligible(
            ViewportCheck::Single { x: 0.0, y: 0.0, w: 560.0, h: 312.0 },
            &cfg,
            target,
            true
        ));
        assert!(viewport_eligible(
            ViewportCheck::Single { x: 0.0, y: 0.0, w: 1120.0, h: 624.0 },
            &cfg,
            target,
            true
        ));
        assert_eq!(
            color_srv_format(DXGI_FORMAT_R16G16B16A16_TYPELESS),
            Some((DXGI_FORMAT_R16G16B16A16_FLOAT, false))
        );
        assert_eq!(
            color_srv_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
            Some((DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, true))
        );
        assert_eq!(color_srv_format(DXGI_FORMAT_R8_UINT), None);
        assert_eq!(
            depth_srv_format(DXGI_FORMAT_R32G8X24_TYPELESS),
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        );
        assert_eq!(depth_srv_format(DXGI_FORMAT_D32_FLOAT), None);
        assert_eq!(depth_srv_format(DXGI_FORMAT_D24_UNORM_S8_UINT), None);
    }

    #[test]
    fn soft_reset_keeps_same_size_tier2_image_and_unbinds_otherwise() {
        let s1120 = pack_size(1120, 624);
        let s1280 = pack_size(1280, 720);
        let s560 = pack_size(560, 312);
        let img = 0x1000usize;

        assert_eq!(plan_draw_reset(true, true, STATE_DEFAULT, 0, 0, s1120), ResetAction::Noop);
        assert_eq!(plan_draw_reset(false, false, STATE_DEFAULT, 0, 0, 0), ResetAction::Noop);

        // Same-size Tier 2 skip pauses combiners without unbinding, then stays a no-op.
        assert_eq!(plan_draw_reset(true, true, STATE_IMAGE, img, s1120, s1120), ResetAction::SoftPause);
        assert_eq!(plan_draw_reset(true, true, STATE_DEFAULT, img, s1120, s1120), ResetAction::Noop);

        // Any size mismatch (smaller or larger) or ineligible target triggers full unbind.
        assert_eq!(plan_draw_reset(true, true, STATE_IMAGE, img, s1120, s560), ResetAction::Full);
        assert_eq!(plan_draw_reset(true, true, STATE_DEFAULT, img, s1120, s1280), ResetAction::Full);
        assert_eq!(plan_draw_reset(true, false, STATE_IMAGE, img, s1120, 0), ResetAction::Full);
        assert_eq!(plan_draw_reset(true, false, STATE_DEFAULT, img, s1120, 0), ResetAction::Full);
        assert_eq!(plan_draw_reset(true, true, STATE_IMAGE, img, s1120, 0), ResetAction::Full);

        // Unknown/dirty state, Tier 1 mode, or Tier 1 tag always full-resets.
        assert_eq!(plan_draw_reset(true, true, STATE_DIRTY, 0, 0, s1120), ResetAction::Full);
        assert_eq!(plan_draw_reset(true, true, STATE_DIRTY, img, s1120, s1120), ResetAction::Full);
        assert_eq!(plan_draw_reset(false, true, 5, 0, 0, s1120), ResetAction::Full);
        assert_eq!(plan_draw_reset(false, true, STATE_DEFAULT, img, s1120, s1120), ResetAction::Full);
        assert_eq!(plan_draw_reset(true, true, 1, img, s1120, s1120), ResetAction::Full);
    }

    #[test]
    fn tier2_plan_reenables_parked_image_and_rejects_mismatched_size() {
        let s960 = pack_size(960, 544);
        let s1120 = pack_size(1120, 624);
        let s560 = pack_size(560, 312);
        let old_ptr = 0x1000usize;
        let new_ptr = 0x2000usize;

        // Matching active and soft-paused parked SRI stay lock-free.
        assert_eq!(plan_tier2(STATE_IMAGE, old_ptr, s1120, s1120, old_ptr, s1120), Tier2Action::Keep);
        assert_eq!(
            plan_tier2(STATE_DEFAULT, old_ptr, s1120, s1120, old_ptr, s1120),
            Tier2Action::ReenableCombiners
        );

        // Torn global (ptr, size) during 960->1120 resize must never retain undersized 960 SRI.
        assert_eq!(plan_tier2(STATE_IMAGE, old_ptr, s960, s1120, old_ptr, s1120), Tier2Action::SlowLookup);
        assert_eq!(plan_tier2(STATE_DEFAULT, old_ptr, s960, s1120, old_ptr, s1120), Tier2Action::SlowLookup);

        // Positive hit ignores stale pub_size because cur_size is per-list for pinned old_ptr.
        assert_eq!(plan_tier2(STATE_IMAGE, old_ptr, s1120, s1120, old_ptr, s960), Tier2Action::Keep);

        // Negative-reject skips SRI mutex for sub-res RTs and before first upscale.
        assert_eq!(plan_tier2(STATE_DEFAULT, 0, 0, s560, old_ptr, s1120), Tier2Action::SizeMismatch);
        assert_eq!(plan_tier2(STATE_IMAGE, old_ptr, s1120, s560, old_ptr, s1120), Tier2Action::SizeMismatch);
        assert_eq!(plan_tier2(STATE_DEFAULT, 0, 0, s1120, 0, 0), Tier2Action::SizeMismatch);

        // Pointer replaced or dirty state falls through to mutex lookup (or SizeMismatch if resized away).
        assert_eq!(plan_tier2(STATE_IMAGE, old_ptr, s1120, s1120, new_ptr, s1120), Tier2Action::SlowLookup);
        assert_eq!(plan_tier2(STATE_DEFAULT, old_ptr, s960, s960, new_ptr, s1120), Tier2Action::SizeMismatch);
        assert_eq!(plan_tier2(STATE_DIRTY, 0, 0, s1120, old_ptr, s1120), Tier2Action::SlowLookup);
        assert_eq!(plan_tier2(STATE_DIRTY, 0, 0, s560, old_ptr, s1120), Tier2Action::SizeMismatch);
    }
}
