//! The display planes of a present, drawn into the window's back buffer.
//!
//! The title hands the display one or two planes with each present
//! (`frame_end`): its back buffer, and, where its video settings ask for a
//! user interface of its own size (its Series S preset does), a second
//! back buffer that its HUD phase draws the whole interface into: start
//! screen, menus, map, HUD (`pass_rphase_hud_postfx_q`; with one plane it
//! draws the interface into a target of its own and lays that over its
//! back buffer itself). Each plane covers the whole screen (the placement
//! it passes is the constant 0, 0, 1, 1) whatever its size, and the
//! console's display lays them over each other.
//!
//! The window's back buffer has the first plane's resolution. Later planes
//! are sampled over the full buffer and blended in the order the title
//! gives them, so a 4K interface scales to a 1080p scene. The interface is
//! premultiplied by its alpha when drawn into its cleared target, so the
//! composition uses blend factors one and one minus source alpha.
//!
//! Not read in the title: the blend its own one-plane path uses for the
//! same picture, and the order under an HDR output mode, where `frame_end`
//! gives the interface first (the layer reports no such mode).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

fn parse_sdr_tone(raw: Option<&str>, default: bool) -> bool {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    if raw == "0" || raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("false") {
        false
    } else if raw == "1" || raw.eq_ignore_ascii_case("on") || raw.eq_ignore_ascii_case("true") {
        true
    } else {
        default
    }
}

/// Default deep-shadow toe strength when `LARP_SDR_TONE_V2=1` is enabled.
/// Kept modest (`0.45`) so it pairs cleanly with `LARP_AMBIENT_V2=1` without
/// double-lifting outdoor shade or washing out interiors; override with
/// `LARP_SDR_TONE_LIFT` (`0.0..=2.0`, e.g. `0.8` standalone, `0.0` for
/// contrast/shoulder/vibrance/dither only).
const DEFAULT_SDR_TONE_V2_LIFT: f32 = 0.45;
const MAX_SDR_TONE_V2_LIFT: f32 = 2.0;

const FLAG_HDR: u32 = 1;
const FLAG_UI_TO_PQ: u32 = 2;
const FLAG_SDR_TONE_V1: u32 = 4;
const FLAG_SDR_TONE_V2: u32 = 8;

fn parse_sdr_tone_v2(raw: Option<&str>) -> bool {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    raw == "1"
        || raw.eq_ignore_ascii_case("on")
        || raw.eq_ignore_ascii_case("true")
        || raw.eq_ignore_ascii_case("yes")
}

/// Whether the opt-in filmic SDR tone curve (`LARP_SDR_TONE_V2=1`) is enabled.
/// Default off (preserves exact stock v1 `sdr_tone` output).
pub(crate) fn sdr_tone_v2_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_sdr_tone_v2(std::env::var("LARP_SDR_TONE_V2").ok().as_deref()))
}

fn parse_sdr_tone_lift(raw: Option<&str>) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or(DEFAULT_SDR_TONE_V2_LIFT, |v| v.min(MAX_SDR_TONE_V2_LIFT))
}

fn sdr_tone_lift() -> f32 {
    static LIFT: OnceLock<f32> = OnceLock::new();
    *LIFT.get_or_init(|| parse_sdr_tone_lift(std::env::var("LARP_SDR_TONE_LIFT").ok().as_deref()))
}

fn sdr_tone_dither_amp(format: DXGI_FORMAT) -> f32 {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => 1.0 / 255.0,
        DXGI_FORMAT_R10G10B10A2_UNORM => 1.0 / 1023.0,
        _ => 0.0,
    }
}

fn plane_flags(hdr: bool, ui_over: bool, apply_tone: bool, v2: bool) -> u32 {
    if hdr && ui_over {
        FLAG_UI_TO_PQ
    } else if hdr {
        FLAG_HDR
    } else if apply_tone && v2 {
        FLAG_SDR_TONE_V2
    } else if apply_tone {
        FLAG_SDR_TONE_V1
    } else {
        0
    }
}

/// Whether the lightweight SDR scene-plane contrast rebalance is enabled.
/// Defaults to on whenever the RDNA1 ambient GI stand-in or `LARP_SDR_TONE_V2`
/// is active; override with `LARP_SDR_TONE=0` (master off) or `LARP_SDR_TONE=1`.
pub(crate) fn sdr_tone_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_SDR_TONE").ok();
        parse_sdr_tone(raw.as_deref(), crate::ambient_rdna1::on() || sdr_tone_v2_on())
    })
}

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// Whether `fmt` is an SDR UNORM format eligible for the SDR tone curve.
pub(crate) fn is_sdr_tone_format(fmt: DXGI_FORMAT) -> bool {
    matches!(fmt, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM)
}

/// Whether `desc` is a single-sampled 2D texture whose format can be safely
/// viewed as one of the SDR UNORM SRV formats without an invalid typed cast.
pub(crate) fn is_srv_compatible_sdr(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.SampleDesc.Count == 1
        && (desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0) == 0
        && (is_sdr_tone_format(desc.Format)
            || matches!(
                desc.Format,
                DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_R10G10B10A2_TYPELESS
            ))
}

const SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
Texture2D<float4> over_plane : register(t1);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float paper_white_nits;
    uint flags;
    float tone_lift;
    float dither_amp;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
float4 sdr_ui_to_pq(float4 col, float paper_white) {
    float alpha = saturate(col.a);
    float3 straight = col.rgb / max(alpha, 1e-4);
    float3 lin709 = pow(saturate(straight), 2.2);
    float3 lin2020 = float3(
        0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
        0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
        0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
    );
    return float4(linear_to_pq(lin2020 * paper_white) * alpha, alpha);
}
float3 sdr_tone(float3 rgb) {
    // flags & 4: SDR scene-plane rebalance (lifts crushed mid-shadows while
    // keeping pure black at 0 for night skies and softly rolling off clipped
    // sunlit highlights; never applied to HUD/UI planes).
    float3 lin = pow(saturate(rgb), 2.2);
    float y = dot(lin, float3(0.2126, 0.7152, 0.0722));
    float lifted = y + 0.012 * (y / (y + 0.008)) * exp(-y * 10.0);
    // Normalize (k = 0.08, scale 1 + k) so pure white (y = 1) maps to ~1.0 (255/255).
    float mapped = (lifted * 1.08) / (1.0 + 0.08 * lifted);
    float scale = (y > 1e-6) ? min(mapped / y, 2.2) : 2.2;
    float3 out_lin = lin * scale;
    float out_y = dot(out_lin, float3(0.2126, 0.7152, 0.0722));
    out_lin = max(lerp(out_y.xxx, out_lin, 1.05), 0.0);
    return pow(saturate(out_lin), 1.0 / 2.2);
}
float ign_dither(float2 pos) {
    // Spatial-only triangular-PDF interleaved gradient noise in [-1, 1]
    // (zero texture fetches; identical across real and FG-generated frames).
    float n1 = frac(52.9829189 * frac(dot(pos, float2(0.06711056, 0.00583715))));
    float n2 = frac(52.9829189 * frac(dot(pos + float2(5.588238, 5.588238), float2(0.06711056, 0.00583715))));
    return (n1 + n2) - 1.0;
}
float3 sdr_tone_v2(float3 rgb, float2 pos, float lift, float dither) {
    // flags & 8: opt-in filmic SDR scene-plane grade (LARP_SDR_TONE_V2=1).
    // Tight deep-shadow toe (0..0.03 linear, exact 0 -> 0), gentle S-curve
    // around 20% linear (fades out in deep toe and shoulder so lit interiors
    // stay rich), smooth C1 highlight shoulder above 0.48 linear (softens hot
    // speculars without v1's concave mid/high lift), perceptual tone-masked
    // vibrance + subtle luminance-keyed AgX-like highlight desaturation, and
    // per-channel zero-safe TPDF dither for 8/10-bit UNORM output.
    float3 lin = pow(saturate(rgb), 2.2);
    float y = dot(lin, float3(0.2126, 0.7152, 0.0722));
    float toe = (0.0085 * lift) * (y / (y + 0.0035)) * exp(-y * 32.0);
    float toe_scale = (y > 1e-7) ? min((y + toe) / y, 2.30) : 2.30;
    float y1 = y * toe_scale;
    float s_curve = 0.20 * pow(max(y1, 1e-6) * 5.0, 1.055);
    float w_s = smoothstep(0.012, 0.075, y1) * (1.0 - smoothstep(0.42, 0.80, y1));
    float y2 = lerp(y1, s_curve, w_s);
    float t = saturate((y2 - 0.48) * (1.0 / 0.52));
    float y_out = (y2 > 0.48) ? (0.48 + 0.52 * (t - 0.075 * t * t * (1.0 - 0.5 * t))) : y2;
    float scale = (y > 1e-7) ? (y_out / y) : toe_scale;
    // Hue-preserving headroom cap: prevent gain from hard-clipping a saturated
    // primary channel past 1.0 without washing neon hues toward white.
    float in_peak = max(lin.r, max(lin.g, lin.b));
    scale = min(scale, (in_peak > 1e-7) ? rcp(in_peak) : scale);
    float3 out_s = pow(saturate(lin * scale), 1.0 / 2.2);
    float sy = dot(out_s, float3(0.2126, 0.7152, 0.0722));
    float smax = max(out_s.r, max(out_s.g, out_s.b));
    float smin = min(out_s.r, min(out_s.g, out_s.b));
    float sat = smax - smin;
    float vib_mask = smoothstep(0.14, 0.34, sy) * (1.0 - smoothstep(0.68, 0.90, sy));
    float vib_gain = 1.0 + 0.12 * (1.0 - sat) * vib_mask;
    float hi_mask = smoothstep(0.80, 0.99, sy);
    float chroma = vib_gain * (1.0 - 0.14 * hi_mask * hi_mask);
    out_s = saturate(lerp(sy.xxx, out_s, chroma));
    [branch]
    if (dither > 0.0) {
        out_s = saturate(out_s + step(1e-5, out_s) * (ign_dither(pos) * dither));
    }
    return out_s;
}
float4 texel(Corner c) : SV_Target {
    float4 col = plane.Sample(stretch, c.uv);
    // flags & 2: SDR UI plane over HDR10 PQ back buffer (un-premultiply before sRGB->PQ, then re-premultiply)
    [branch]
    if ((flags & 2u) != 0u) {
        col = sdr_ui_to_pq(col, paper_white_nits);
    } else if ((flags & 8u) != 0u) {
        col.rgb = sdr_tone_v2(col.rgb, c.at.xy, tone_lift, dither_amp);
    } else if ((flags & 4u) != 0u) {
        col.rgb = sdr_tone(col.rgb);
    }
    return col;
}
float4 texel_over(Corner c) : SV_Target {
    float4 scene = plane.Sample(stretch, c.uv);
    float4 over = over_plane.Sample(stretch, c.uv);
    [branch]
    if ((flags & 8u) != 0u) {
        scene.rgb = sdr_tone_v2(scene.rgb, c.at.xy, tone_lift, dither_amp);
    } else if ((flags & 4u) != 0u) {
        scene.rgb = sdr_tone(scene.rgb);
    }
    [branch]
    if ((flags & 2u) != 0u) {
        over = sdr_ui_to_pq(over, paper_white_nits);
    }
    // Premultiplied source-over: matches D3D12_BLEND_ONE / D3D12_BLEND_INV_SRC_ALPHA.
    return over + scene * (1.0 - saturate(over.a));
}
"#;

/// Views of planes, in a heap of ours used as a ring: a view lasts until
/// its list has run, and a present records one for each plane it draws.
const VIEWS: u32 = 64;
const _: () = assert!(VIEWS >= 2 && VIEWS.is_power_of_two());

/// What the planes are drawn with: the heap of their views, the root
/// signature, and a pipeline for each back buffer format, blending or not
/// (`None`: the host refused).
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, bool, Option<ID3D12PipelineState>)>>,
    // Wired in dlssfg.rs after Wave 2 review
    #[allow(dead_code)]
    root_over: OnceLock<Option<ID3D12RootSignature>>,
    // Wired in dlssfg.rs after Wave 2 review
    #[allow(dead_code)]
    made_over: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "present planes: nothing to draw them with, only the first is shown, if it has the window's size");
            None
        }
    })
    .as_ref()
}

fn make_root(device: &ID3D12Device, num_srvs: u32) -> windows::core::Result<ID3D12RootSignature> {
    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: num_srvs,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
    };
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
    ];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        MaxLOD: f32::MAX,
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        ..Default::default()
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 1,
        pStaticSamplers: &sampler,
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    // SAFETY: the description points at the live parameter, range and sampler;
    // the blob's bytes are used before it is dropped.
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

fn make_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    ps_entry: windows::core::PCSTR,
    format: DXGI_FORMAT,
    blend: bool,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::s;
    let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
    let ps = crate::host::compile(SOURCE, ps_entry, s!("ps_5_1"))?;
    let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
    let mut blending = D3D12_BLEND_DESC::default();
    blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: blend.into(),
        SrcBlend: D3D12_BLEND_ONE,
        DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D12_BLEND_OP_ADD,
        SrcBlendAlpha: D3D12_BLEND_ONE,
        DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D12_BLEND_OP_ADD,
        LogicOp: D3D12_LOGIC_OP_NOOP,
        RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
        ..Default::default()
    };
    let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
    targets[0] = format;
    // SAFETY: the description points at live data through the call.
    unsafe {
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            VS: code(&vs[..]),
            PS: code(&ps[..]),
            BlendState: blending,
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: targets,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        device.CreateGraphicsPipelineState(&desc)
    }
}

fn srv_desc(viewed: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    }
}

fn note_sdr_tone_active(format: DXGI_FORMAT, viewed: DXGI_FORMAT, v2: bool, lift: f32) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        if v2 {
            tracing::info!(
                format = format.0,
                viewed = viewed.0,
                lift,
                dither_amp = sdr_tone_dither_amp(format),
                "present planes: SDR tone v2 active (LARP_SDR_TONE_V2=1; set LARP_SDR_TONE_V2=0 for v1 or LARP_SDR_TONE=0 to disable)"
            );
        } else {
            tracing::info!(
                format = format.0,
                viewed = viewed.0,
                "present planes: SDR tone rebalance active (set LARP_SDR_TONE=0 to disable)"
            );
        }
    }
}

/// Reserves two contiguous SRV slots `(first, first + 1)` in `[0, VIEWS)`.
/// When `next` sits on `VIEWS - 1`, skips that trailing slot so the table never
/// straddles the end of the descriptor heap.
// Wired in dlssfg.rs after Wave 2 review
#[allow(dead_code)]
fn alloc_pair_from(next: &AtomicU32) -> (u32, u32) {
    let mut cur = next.load(Ordering::Relaxed);
    loop {
        let start = cur % VIEWS;
        let (first, step) = if start + 1 < VIEWS { (start, 2) } else { (0, 3) };
        match next.compare_exchange_weak(cur, cur.wrapping_add(step), Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return (first, first + 1),
            Err(actual) => cur = actual,
        }
    }
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let root = make_root(device, 1)?;
        // SAFETY: plain heap creation and queries.
        unsafe {
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                made: Mutex::default(),
                root_over: OnceLock::new(),
                made_over: Mutex::default(),
            })
        }
    }

    fn handles(&self, slot: u32) -> (D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE) {
        let offset = slot * self.step;
        (
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + offset as usize },
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(offset) },
        )
    }

    /// The pipeline that draws into a target of `format`, blending over it
    /// (`blend`) or not.
    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (format.0, blend)) {
            return pipeline.clone();
        }
        let pipeline = match make_pipeline(device, &self.root, windows::core::s!("texel"), format, blend) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, blend, "present planes: no pipeline to draw one, it is not shown");
                None
            }
        };
        made.push((format.0, blend, pipeline.clone()));
        pipeline
    }

    // Wired in dlssfg.rs after Wave 2 review
    #[allow(dead_code)]
    fn root_over(&self, device: &ID3D12Device) -> Option<&ID3D12RootSignature> {
        self.root_over
            .get_or_init(|| match make_root(device, 2) {
                Ok(root) => Some(root),
                Err(e) => {
                    tracing::warn!(error = %e, "present planes: no fused root signature, falling back to separate passes");
                    None
                }
            })
            .as_ref()
    }

    // Wired in dlssfg.rs after Wave 2 review
    #[allow(dead_code)]
    fn pipeline_over(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<(&ID3D12RootSignature, ID3D12PipelineState)> {
        let root = self.root_over(device)?;
        let mut made = self.made_over.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pipeline)) = made.iter().find(|m| m.0 == format.0) {
            return pipeline.clone().map(|p| (root, p));
        }
        let pipeline = match make_pipeline(device, root, windows::core::s!("texel_over"), format, false) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, "present planes: no fused pipeline, falling back to separate passes");
                None
            }
        };
        made.push((format.0, pipeline.clone()));
        pipeline.map(|p| (root, p))
    }
}

/// Records into `list`, a list of the layer's own, the draw of `plane`
/// over all of `back`: `back` a render target of `size` and `format`,
/// `plane` readable by pixel shaders and viewed as `viewed`; blended over
/// what `back` holds (`blend`) or in place of it. The draw sets the list's
/// descriptor heap, root signature, pipeline, target, viewport, scissor
/// and topology and puts none of them back. False if nothing was drawn.
pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
) -> bool {
    record_with_tone(host, list, back, size, format, plane, viewed, blend, false)
}

/// Like [`record`], optionally applying the SDR shadow-lift / highlight-rolloff
/// curve when `tone_sdr` is true (ignored when HDR10 output is active, when
/// `blend` is true for HUD/UI overlays, or for non-SDR formats).
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_with_tone(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    tone_sdr: bool,
) -> bool {
    let Some(pass) = pass(&host.device) else { return false };
    let Some(pipeline) = pass.pipeline(&host.device, format, blend) else { return false };
    let slot = pass.next.fetch_add(1, Ordering::Relaxed) % VIEWS;
    let view = srv_desc(viewed);
    let (cpu, gpu) = pass.handles(slot);
    let target = host.rtv(0, Some(back), None);
    // SAFETY: an open list; a slot of our heap; live resources and objects
    // (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view), cpu);
        crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        let hdr = crate::hdr::hdr_active();
        let apply_tone = tone_sdr && !hdr && !blend && is_sdr_tone_format(viewed);
        let v2 = apply_tone && sdr_tone_v2_on();
        let lift = if v2 { sdr_tone_lift() } else { 0.0 };
        let dither = if v2 { sdr_tone_dither_amp(format) } else { 0.0 };
        if apply_tone {
            note_sdr_tone_active(format, viewed, v2, lift);
        }
        let flags = plane_flags(hdr, blend, apply_tone, v2);
        let constants = [crate::hdr::paper_white().to_bits(), flags, lift.to_bits(), dither.to_bits()];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

/// Records an opaque [`record_with_tone`] draw of `scene` fused with a
/// premultiplied alpha-blended [`record`] draw of `over` into `back` in one
/// fullscreen pass, avoiding the intermediate write and read-back of `back`.
/// `back` must be a render target of `size` and `format`, and both `scene` and
/// `over` must be readable by pixel shaders. Returns `false` without recording
/// when `format` is an sRGB RTV (whose OM blend runs in linear space) or the
/// fused root signature/pipeline is unavailable, so callers can fall back to
/// separate passes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_scene_and_over(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    scene: &ID3D12Resource,
    scene_viewed: DXGI_FORMAT,
    over: &ID3D12Resource,
    over_viewed: DXGI_FORMAT,
    tone_sdr: bool,
) -> bool {
    if matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB) {
        return false;
    }
    let Some(pass) = pass(&host.device) else { return false };
    let Some((root, pipeline)) = pass.pipeline_over(&host.device, format) else { return false };
    let (scene_slot, over_slot) = alloc_pair_from(&pass.next);
    let (scene_cpu, table_gpu) = pass.handles(scene_slot);
    let (over_cpu, _) = pass.handles(over_slot);
    let scene_view = srv_desc(scene_viewed);
    let over_view = srv_desc(over_viewed);
    let target = host.rtv(0, Some(back), None);
    let hdr = crate::hdr::hdr_active();
    let apply_tone = tone_sdr && !hdr && is_sdr_tone_format(scene_viewed);
    let v2 = apply_tone && sdr_tone_v2_on();
    let lift = if v2 { sdr_tone_lift() } else { 0.0 };
    let dither = if v2 { sdr_tone_dither_amp(format) } else { 0.0 };
    if apply_tone {
        note_sdr_tone_active(format, scene_viewed, v2, lift);
    }
    // flags & 2: SDR UI plane -> HDR10 PQ; flags & 4/8: SDR tone v1/v2 on `scene`.
    let flags = plane_flags(hdr, true, apply_tone, v2);
    let constants = [crate::hdr::paper_white().to_bits(), flags, lift.to_bits(), dither.to_bits()];
    // SAFETY: an open list; two contiguous slots of our heap; live resources
    // and objects (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(scene, Some(&scene_view), scene_cpu);
        crate::shows::wrote(scene_cpu, Some(scene), "as a pass's view of a plane");
        host.device.CreateShaderResourceView(over, Some(&over_view), over_cpu);
        crate::shows::wrote(over_cpu, Some(over), "as a pass's view of an overlay plane");
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, table_gpu);
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sdr_tone_modes() {
        assert!(!parse_sdr_tone(None, false));
        assert!(parse_sdr_tone(None, true));
        assert!(!parse_sdr_tone(Some("0"), true));
        assert!(!parse_sdr_tone(Some("off"), true));
        assert!(!parse_sdr_tone(Some("FALSE"), true));
        assert!(parse_sdr_tone(Some("1"), false));
        assert!(parse_sdr_tone(Some("on"), false));
        assert!(parse_sdr_tone(Some("True"), false));
        assert!(parse_sdr_tone(Some("maybe"), true));
    }

    #[test]
    fn parse_sdr_tone_v2_and_lift_modes() {
        assert!(!parse_sdr_tone_v2(None));
        assert!(!parse_sdr_tone_v2(Some("")));
        assert!(!parse_sdr_tone_v2(Some("0")));
        assert!(!parse_sdr_tone_v2(Some("off")));
        assert!(!parse_sdr_tone_v2(Some("false")));
        assert!(!parse_sdr_tone_v2(Some("maybe")));
        assert!(parse_sdr_tone_v2(Some("1")));
        assert!(parse_sdr_tone_v2(Some(" on ")));
        assert!(parse_sdr_tone_v2(Some("TRUE")));
        assert!(parse_sdr_tone_v2(Some("Yes")));

        assert_eq!(parse_sdr_tone_lift(None), DEFAULT_SDR_TONE_V2_LIFT);
        assert_eq!(parse_sdr_tone_lift(Some("")), DEFAULT_SDR_TONE_V2_LIFT);
        assert_eq!(parse_sdr_tone_lift(Some("abc")), DEFAULT_SDR_TONE_V2_LIFT);
        assert_eq!(parse_sdr_tone_lift(Some("-0.5")), DEFAULT_SDR_TONE_V2_LIFT);
        assert_eq!(parse_sdr_tone_lift(Some("NaN")), DEFAULT_SDR_TONE_V2_LIFT);
        assert_eq!(parse_sdr_tone_lift(Some("inf")), DEFAULT_SDR_TONE_V2_LIFT);
        assert_eq!(parse_sdr_tone_lift(Some("0")), 0.0);
        assert_eq!(parse_sdr_tone_lift(Some(" 0.8 ")), 0.8);
        assert_eq!(parse_sdr_tone_lift(Some("9.5")), MAX_SDR_TONE_V2_LIFT);

        assert_eq!(plane_flags(false, false, false, false), 0);
        assert_eq!(plane_flags(false, false, true, false), FLAG_SDR_TONE_V1);
        assert_eq!(plane_flags(false, false, true, true), FLAG_SDR_TONE_V2);
        assert_eq!(plane_flags(true, false, true, true), FLAG_HDR);
        assert_eq!(plane_flags(true, true, true, true), FLAG_UI_TO_PQ);

        assert_eq!(sdr_tone_dither_amp(DXGI_FORMAT_R8G8B8A8_UNORM), 1.0 / 255.0);
        assert_eq!(sdr_tone_dither_amp(DXGI_FORMAT_B8G8R8A8_UNORM), 1.0 / 255.0);
        assert_eq!(sdr_tone_dither_amp(DXGI_FORMAT_R10G10B10A2_UNORM), 1.0 / 1023.0);
        assert_eq!(sdr_tone_dither_amp(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), 0.0);
        assert_eq!(sdr_tone_dither_amp(DXGI_FORMAT_R16G16B16A16_FLOAT), 0.0);
    }

    #[test]
    fn sdr_tone_format_checks() {
        for fmt in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM] {
            assert!(is_sdr_tone_format(fmt), "expected SDR tone format: {}", fmt.0);
        }
        for fmt in [
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_B8G8R8A8_TYPELESS,
            DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
            DXGI_FORMAT_R10G10B10A2_TYPELESS,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_UNKNOWN,
        ] {
            assert!(!is_sdr_tone_format(fmt), "unexpected SDR tone format: {}", fmt.0);
        }
    }

    #[test]
    fn srv_compatible_sdr_checks() {
        assert_eq!(DXGI_FORMAT_R16G16B16A16_FLOAT.0, 10);
        assert_eq!(DXGI_FORMAT_R10G10B10A2_TYPELESS.0, 23);
        assert_eq!(DXGI_FORMAT_R10G10B10A2_UNORM.0, 24);
        assert_eq!(DXGI_FORMAT_R8G8B8A8_TYPELESS.0, 27);
        assert_eq!(DXGI_FORMAT_R8G8B8A8_UNORM.0, 28);
        assert_eq!(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB.0, 29);
        assert_eq!(DXGI_FORMAT_B8G8R8A8_UNORM.0, 87);
        assert_eq!(DXGI_FORMAT_B8G8R8A8_TYPELESS.0, 90);
        assert_eq!(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB.0, 91);

        let desc = |fmt: DXGI_FORMAT| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };

        for fmt in [
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_TYPELESS,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R10G10B10A2_TYPELESS,
            DXGI_FORMAT_R10G10B10A2_UNORM,
        ] {
            assert!(is_srv_compatible_sdr(&desc(fmt)), "expected SRV-compatible SDR: {}", fmt.0);
        }

        for fmt in [
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R8G8B8A8_UINT,
            DXGI_FORMAT_R10G10B10A2_UINT,
        ] {
            assert!(!is_srv_compatible_sdr(&desc(fmt)), "expected rejection for format: {}", fmt.0);
        }

        let mut msaa = desc(DXGI_FORMAT_R8G8B8A8_UNORM);
        msaa.SampleDesc.Count = 4;
        assert!(!is_srv_compatible_sdr(&msaa));

        let mut deny_srv = desc(DXGI_FORMAT_R8G8B8A8_UNORM);
        deny_srv.Flags = D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
        assert!(!is_srv_compatible_sdr(&deny_srv));

        let mut tex3d = desc(DXGI_FORMAT_R8G8B8A8_UNORM);
        tex3d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        assert!(!is_srv_compatible_sdr(&tex3d));
    }

    #[test]
    fn plane_shaders_compile() {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).expect("corner vs compiles");
        let ps = crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1")).expect("texel ps compiles");
        assert!(!vs.is_empty() && !ps.is_empty());
    }

    #[test]
    fn fused_plane_shader_compiles() {
        use windows::core::s;
        let ps = crate::host::compile(SOURCE, s!("texel_over"), s!("ps_5_1")).expect("texel_over ps compiles");
        assert!(!ps.is_empty());
    }

    #[test]
    fn alloc_pair_stays_contiguous_across_wrap() {
        let next = AtomicU32::new(0);
        assert_eq!(alloc_pair_from(&next), (0, 1));
        assert_eq!(alloc_pair_from(&next), (2, 3));
        assert_eq!(next.fetch_add(1, Ordering::Relaxed) % VIEWS, 4);
        assert_eq!(alloc_pair_from(&next), (5, 6));

        let tail = AtomicU32::new(VIEWS - 2);
        assert_eq!(alloc_pair_from(&tail), (VIEWS - 2, VIEWS - 1));
        assert_eq!(alloc_pair_from(&tail), (0, 1));

        let odd_tail = AtomicU32::new(VIEWS - 1);
        assert_eq!(alloc_pair_from(&odd_tail), (0, 1));
        assert_eq!(odd_tail.fetch_add(1, Ordering::Relaxed) % VIEWS, 2);

        let max_tail = AtomicU32::new(u32::MAX);
        assert_eq!(alloc_pair_from(&max_tail), (0, 1));
        assert_eq!(max_tail.load(Ordering::Relaxed), 2);
    }
}
