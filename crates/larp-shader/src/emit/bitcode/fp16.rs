//! Opt-in global native SM 6.2/6.6 FP16 (`half`) lowering pass.
//!
//! `LARP_F16_NATIVE` (`crate::emit::f16native`) only shortens the software
//! `f32 -> f16` narrowing helper emitted when `FAST_FP` is disabled (43 -> 19-24
//! ops); all arithmetic itself still lowers in `f32` (`valu16`, `packed16`,
//! `v_fma_mix*`), and on NVIDIA `FAST_FP` turns the narrowing into 1-op
//! `dx.op.legacyF32ToF16` while `opt` folds internal round-trips, leaving every
//! translated shader executing FP32 ALU.
//!
//! This post-`optimise` pass narrows safe, profitable `f32` ALU chains in pixel
//! and compute shaders to native DXIL `half` (`dx.op.{unary,binary,tertiary,dot2,dot3,dot4}.f16`,
//! `fadd`/`fsub`/`fmul`, `select`, non-loop `phi`), enabling 2x rapid-packed
//! FP16 (`HFMA2`/`HADD2`/`HMUL2`) and halved register pressure on SM 6.2+ GPUs
//! with `Native16BitOpsSupported` (e.g. Turing TU116 / GTX 1660 SUPER).
//!
//! Switches (all default **off**; listed in `crate::SWITCHES` so `VSH5` and
//! `VICMAN02` cache keys isolate every combination cleanly):
//! - `LARP_FP16_WIDE`: default mode for pixel and compute stages (`0`/`off`,
//!   `1`/`safe`, `2`/`wide`). Vertex, mesh, and geometry stages stay `f32`.
//! - `LARP_FP16_PIXEL`: overrides pixel stage mode (takes precedence over `LARP_FP16_WIDE`).
//! - `LARP_FP16_COMPUTE`: overrides compute stage mode (takes precedence over `LARP_FP16_WIDE`).
//!
//! Modes:
//! - `Safe` (`1`): narrows only chains proven inside `[-65504, 65504]` by `f64`
//!   interval analysis (seeded from `saturate`, `frac`, `sin`/`cos`, `sampleCmp*`,
//!   `<= 11`-bit masked `uitofp`/`sitofp`, explicit constant clamps, console
//!   `legacyF16ToF32` / `SigElement.half`, and normal `half` constants) or exact
//!   console-`f16` islands whose every live user is `legacyF32ToF16`.
//! - `Wide` (`2`): adds untainted filtered texture reads (`sample*`, plus
//!   pixel-stage `textureLoad.f32`) and `cbufferLoadLegacy` scalars paired with
//!   a non-constant low-precision/color anchor, clamping exiting unproved values
//!   to `[-65504, 65504]` once at the `fpext` / `bitcast` boundary so `Inf`/`NaN`
//!   cannot leak into bloom or FSR.

use std::collections::HashSet;
use std::hash::BuildHasherDefault;
use std::sync::OnceLock;

use super::{
    Attr, Bin, Cast, Const, FxHashMap, FxHasher, Inst, Module, Op, Term, Ty, TypeDef, V,
    for_each_operand, map_operands,
};

type FxHashSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

/// Largest finite IEEE-754 binary16 value: `(2 - 2^-10) * 2^15`.
const HALF_MAX: f64 = 65_504.0;
const HALF_MAX_BITS: u16 = 0x7BFF;
const HALF_NEG_MAX_BITS: u16 = 0xFBFF;

/// Shader stages eligible for native FP16 lowering (VS/MS/GS stay FP32).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fp16Stage {
    Pixel,
    Compute,
}

/// Aggressiveness level for [`Module::narrow_fp16`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fp16Level {
    Off,
    Safe,
    Wide,
}

/// Per-module inputs supplied by [`crate::emit::shader::Shader::finish`].
pub(crate) struct Fp16Config<'a> {
    pub level: Fp16Level,
    pub pixel: bool,
    /// Output signature IDs whose backward dataflow cone stays `f32`
    /// (`SV_Position`, `SV_Depth*`, `SV_Clip/CullDistance`, `SV_Coverage`,
    /// `SV_StencilRef`, RT/VP array index).
    pub strict_outputs: &'a [u32],
    /// Input signature IDs whose forward cone stays `f32` until `saturate`
    /// (`SV_Position`, `SV_Barycentrics`).
    pub strict_inputs: &'a [u32],
    /// Float input signature IDs originally 16-bit on the console (`SigElement::half`).
    pub half_inputs: &'a [u32],
}

fn parse_level(value: Option<&str>) -> Option<Fp16Level> {
    let raw = value?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "0" | "off" | "false" | "no" => Some(Fp16Level::Off),
        "1" | "on" | "true" | "yes" | "safe" => Some(Fp16Level::Safe),
        "2" | "wide" | "aggressive" => Some(Fp16Level::Wide),
        _ => None,
    }
}

fn resolve_level(wide: Option<Fp16Level>, stage: Option<Fp16Level>) -> Fp16Level {
    stage.or(wide).unwrap_or(Fp16Level::Off)
}

fn read_env(name: &str) -> Option<Fp16Level> {
    let val = std::env::var(name).ok();
    parse_level(val.as_deref())
}

/// Effective opt-in FP16 lowering level for `stage` (cached once per process).
pub(crate) fn level_for(stage: Fp16Stage) -> Fp16Level {
    static LEVELS: OnceLock<(Fp16Level, Fp16Level)> = OnceLock::new();
    let &(pixel, compute) = LEVELS.get_or_init(|| {
        let wide = read_env("LARP_FP16_WIDE");
        (
            resolve_level(wide, read_env("LARP_FP16_PIXEL")),
            resolve_level(wide, read_env("LARP_FP16_COMPUTE")),
        )
    });
    match stage {
        Fp16Stage::Pixel => pixel,
        Fp16Stage::Compute => compute,
    }
}

/// Converts `f32` bits to IEEE-754 binary16 (round-to-nearest-even) iff finite
/// and either signed zero or within `[2^-14, 65504]`. Rejecting subnormal
/// magnitudes keeps tiny epsilon constants (e.g. `1e-6`) in `f32`.
fn f32_to_f16_checked(bits: u32) -> Option<u16> {
    let sign = ((bits >> 16) & 0x8000) as u16;
    let abs = bits & 0x7FFF_FFFF;
    if abs == 0 {
        return Some(sign);
    }
    // 0x3880_0000 = 2^-14 (smallest normal half); 0x477F_E000 = 65504.0.
    if !(0x3880_0000..=0x477F_E000).contains(&abs) {
        return None;
    }
    let rebased = abs - 0x3800_0000;
    let lsb = (rebased >> 13) & 1;
    let rounded = (rebased + 0x0FFF + lsb) >> 13;
    if rounded >= 0x7C00 {
        return None;
    }
    Some(sign | rounded as u16)
}

/// Conservative non-NaN bound in `f64`. `Some(x)` on either side guarantees
/// the value is not `NaN` and respects the finite bound `x` (permitting
/// one-sided bounds from `FMax(unknown, 0.0)` / `FMin(t, 1.0)` under DXIL
/// `maxNum`/`minNum` semantics).
#[derive(Clone, Copy, Default, Debug)]
struct Range {
    lo: Option<f64>,
    hi: Option<f64>,
}

impl Range {
    fn exact(lo: f64, hi: f64) -> Self {
        if lo.is_finite() && hi.is_finite() && lo <= hi {
            Self {
                lo: Some(lo),
                hi: Some(hi),
            }
        } else {
            Self::default()
        }
    }

    fn finite(self) -> Option<(f64, f64)> {
        let (Some(lo), Some(hi)) = (self.lo, self.hi) else {
            return None;
        };
        (lo.is_finite() && hi.is_finite() && lo <= hi).then_some((lo, hi))
    }

    fn fits_half(self) -> bool {
        self.in_bounds(-HALF_MAX, HALF_MAX)
    }

    fn in_bounds(self, min: f64, max: f64) -> bool {
        self.finite().is_some_and(|(lo, hi)| lo >= min && hi <= max)
    }

    fn add(a: Self, b: Self) -> Self {
        let (Some((l1, h1)), Some((l2, h2))) = (a.finite(), b.finite()) else {
            return Self::default();
        };
        Self::exact(l1 + l2, h1 + h2)
    }

    fn sub(a: Self, b: Self) -> Self {
        let (Some((l1, h1)), Some((l2, h2))) = (a.finite(), b.finite()) else {
            return Self::default();
        };
        Self::exact(l1 - h2, h1 - l2)
    }

    fn mul(a: Self, b: Self) -> Self {
        let (Some((l1, h1)), Some((l2, h2))) = (a.finite(), b.finite()) else {
            return Self::default();
        };
        let p = [l1 * l2, l1 * h2, h1 * l2, h1 * h2];
        if !p.iter().all(|x| x.is_finite()) {
            return Self::default();
        }
        let lo = p.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = p.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        Self::exact(lo, hi)
    }

    fn sq(a: Self) -> Self {
        let Some((l, h)) = a.finite() else {
            return Self::default();
        };
        let p0 = l * l;
        let p1 = h * h;
        let lo = if l <= 0.0 && h >= 0.0 { 0.0 } else { p0.min(p1) };
        Self::exact(lo, p0.max(p1))
    }

    fn fabs(a: Self) -> Self {
        let Some((l, h)) = a.finite() else {
            return Self::default();
        };
        let lo = if l <= 0.0 && h >= 0.0 {
            0.0
        } else {
            l.abs().min(h.abs())
        };
        Self::exact(lo, l.abs().max(h.abs()))
    }

    fn fmax(a: Self, b: Self) -> Self {
        let lo = match (a.lo, b.lo) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        };
        let hi = match (a.hi, b.hi) {
            (Some(x), Some(y)) => Some(x.max(y)),
            _ => None,
        };
        match (lo, hi) {
            (Some(l), Some(h)) if l > h => Self::default(),
            _ => Self { lo, hi },
        }
    }

    fn fmin(a: Self, b: Self) -> Self {
        let lo = match (a.lo, b.lo) {
            (Some(x), Some(y)) => Some(x.min(y)),
            _ => None,
        };
        let hi = match (a.hi, b.hi) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        };
        match (lo, hi) {
            (Some(l), Some(h)) if l > h => Self::default(),
            _ => Self { lo, hi },
        }
    }

    fn union(a: Self, b: Self) -> Self {
        let (Some((l1, h1)), Some((l2, h2))) = (a.finite(), b.finite()) else {
            return Self::default();
        };
        Self::exact(l1.min(l2), h1.max(h2))
    }
}

#[derive(Clone, Copy, Default)]
struct Info {
    range: Range,
    /// Derived purely from console `f16` values, `[0, 1]` clamps, `<= 11`-bit
    /// integer unpacks, `sampleCmp*`, or representable normal `half` constants.
    low_prec: bool,
    /// In `Fp16Level::Wide`: untainted texture-color / paired-CBV shading value.
    soft_color: bool,
    /// Non-constant `low_prec` or `soft_color` (prevents bare constants from
    /// pulling unrelated `cbufferLoadLegacy` matrices into `soft_color`).
    soft_anchor: bool,
}

fn dominates(a: usize, mut b: usize, idom: &[usize]) -> bool {
    loop {
        if a == b {
            return true;
        }
        if b == 0 || idom[b] == usize::MAX || idom[b] == b {
            return false;
        }
        b = idom[b];
    }
}

fn uf_find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let p = parent[x as usize];
        parent[x as usize] = parent[p as usize];
        x = parent[x as usize];
    }
    x
}

fn uf_union(parent: &mut [u32], a: u32, b: u32) {
    let ra = uf_find(parent, a);
    let rb = uf_find(parent, b);
    if ra != rb {
        if ra < rb {
            parent[rb as usize] = ra;
        } else {
            parent[ra as usize] = rb;
        }
    }
}

fn push_detached(insts: &mut Vec<Inst>, ty: Ty, op: Op) -> u32 {
    let id = insts.len() as u32;
    insts.push(Inst { ty, op });
    id
}

fn append_after(
    def_id: u32,
    new_id: u32,
    def_block: &[usize],
    is_phi: &[bool],
    after_phis: &mut [Vec<u32>],
    after_inst: &mut FxHashMap<u32, Vec<u32>>,
) {
    if is_phi[def_id as usize] {
        after_phis[def_block[def_id as usize]].push(new_id);
    } else {
        after_inst.entry(def_id).or_default().push(new_id);
    }
}

fn for_each_float_op(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Select(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Phi(arms) => {
            for &(v, _) in arms {
                f(v);
            }
        }
        Op::Call(_, args) => {
            for &a in args.iter().skip(1) {
                f(a);
            }
        }
        _ => {}
    }
}

impl Module {
    fn dx_short(&self, f: u32) -> &str {
        self.funcs[f as usize]
            .name
            .strip_prefix("dx.op.")
            .unwrap_or("")
    }

    fn fp16_dx_func(&mut self, name: &str, ret: Ty, param_ty: Ty, arity: usize) -> u32 {
        let i32_ty = self.int(32);
        let mut params = Vec::with_capacity(1 + arity);
        params.push(i32_ty);
        params.resize(1 + arity, param_ty);
        let fty = self.func_ty(ret, params);
        self.ptr(fty);
        let V::Func(f) = self.function(&format!("dx.op.{name}"), fty, Some(Attr::ReadNone), false)
        else {
            unreachable!()
        };
        f
    }

    fn is_legacy_f16_to_f32(&self, id: u32) -> Option<V> {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        (args.len() == 2
            && self.dx_short(*f) == "legacyF16ToF32"
            && self.int_value(args[0]) == Some(131))
        .then(|| args[1])
    }

    fn is_legacy_f32_to_f16(&self, id: u32) -> Option<V> {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        (args.len() == 2
            && self.dx_short(*f) == "legacyF32ToF16"
            && self.int_value(args[0]) == Some(130))
        .then(|| args[1])
    }

    fn is_half_load_input(&self, id: u32, half_inputs: &[u32]) -> bool {
        if half_inputs.is_empty() {
            return false;
        }
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return false;
        };
        self.dx_short(*f) == "loadInput.f32"
            && args
                .get(1)
                .and_then(|&v| self.int_value(v))
                .and_then(|s| u32::try_from(s).ok())
                .is_some_and(|sig| half_inputs.contains(&sig))
    }

    fn small_uint_max(&self, v: V) -> Option<u32> {
        if let Some(k) = self.int_value(v) {
            return u32::try_from(k).ok().filter(|&x| x <= 0x7FF);
        }
        if let TypeDef::Int(bits) = self.types[self.type_of(v).0 as usize]
            && (1..=11).contains(&bits)
        {
            return Some((1u32 << bits) - 1);
        }
        let V::Inst(i) = v else {
            return None;
        };
        match &self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => {
                let mask = |x: V| {
                    self.int_value(x)
                        .and_then(|k| u32::try_from(k).ok())
                        .filter(|&m| m <= 0x7FF)
                };
                match (mask(*a), mask(*b)) {
                    (Some(x), Some(y)) => Some(x & y),
                    (Some(x), None) | (None, Some(x)) => Some(x),
                    (None, None) => None,
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                if let TypeDef::Int(bits) = self.types[self.type_of(*x).0 as usize]
                    && (1..=11).contains(&bits)
                {
                    Some((1u32 << bits) - 1)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn small_sint_range(&self, v: V) -> Option<(f64, f64)> {
        if let Some(k) = self.int_value(v)
            && (-1024..=1024).contains(&k)
        {
            return Some((k as f64, k as f64));
        }
        let V::Inst(i) = v else {
            return None;
        };
        let Op::Bin(Bin::AShr, V::Inst(j), sh2) = self.insts[i as usize].op else {
            return None;
        };
        let s2 = self.int_value(sh2)?;
        if !(21..=31).contains(&s2) {
            return None;
        }
        let Op::Bin(Bin::Shl, _, sh1) = self.insts[j as usize].op else {
            return None;
        };
        if self.int_value(sh1) != Some(s2) {
            return None;
        }
        let half = 1i64 << (31 - s2);
        Some((-half as f64, (half - 1) as f64))
    }

    fn is_cbv_float(&self, mut v: V, tainted: &[bool], fwd_tainted: &[bool]) -> bool {
        if let V::Inst(i) = v
            && let Op::Cast(Cast::Bitcast, inner) = self.insts[i as usize].op
        {
            if tainted[i as usize] || fwd_tainted[i as usize] {
                return false;
            }
            v = inner;
        }
        let V::Inst(i) = v else {
            return false;
        };
        if tainted[i as usize] || fwd_tainted[i as usize] {
            return false;
        }
        let Op::Extract(V::Inst(agg), idx) = self.insts[i as usize].op else {
            return false;
        };
        if idx >= 4 {
            return false;
        }
        let Op::Call(f, _) = &self.insts[agg as usize].op else {
            return false;
        };
        self.dx_short(*f).starts_with("cbufferLoadLegacy.")
    }

    fn narrow_call_target(&self, f: u32, args: &[V]) -> Option<(&'static str, i64, usize)> {
        let op = args.first().and_then(|&v| self.int_value(v))?;
        match (self.dx_short(f), op, args.len()) {
            ("unary.f32", 6 | 7 | 12 | 13 | 21 | 23 | 24 | 25 | 26..=29, 2) => {
                Some(("unary.f16", op, 1))
            }
            ("binary.f32", 35 | 36, 3) => Some(("binary.f16", op, 2)),
            ("tertiary.f32", 46, 4) => Some(("tertiary.f16", op, 3)),
            ("dot2.f32", 54, 5) => Some(("dot2.f16", op, 4)),
            ("dot3.f32", 55, 7) => Some(("dot3.f16", op, 6)),
            ("dot4.f32", 56, 9) => Some(("dot4.f16", op, 8)),
            _ => None,
        }
    }

    fn op_weight(&self, id: u32) -> usize {
        match &self.insts[id as usize].op {
            Op::Bin(Bin::Sub, a, _) if self.is_fp_zero(*a) => 0,
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, ..) | Op::Select(..) => 1,
            Op::Phi(..) => 0,
            Op::Call(f, args) => match self.dx_short(*f) {
                "dot2.f32" => 2,
                "dot3.f32" => 3,
                "dot4.f32" => 4,
                "unary.f32" | "binary.f32" | "tertiary.f32" => usize::from(!args.is_empty()),
                _ => 0,
            },
            _ => 0,
        }
    }

    fn val_info(&self, v: V, infos: &[Info]) -> Info {
        match v {
            V::Const(c) => match self.consts[c as usize].1 {
                Const::Float(bits) => {
                    let x = f64::from(f32::from_bits(bits));
                    Info {
                        range: Range::exact(x, x),
                        low_prec: f32_to_f16_checked(bits).is_some(),
                        soft_color: false,
                        soft_anchor: false,
                    }
                }
                _ => Info::default(),
            },
            V::Inst(i) => infos[i as usize],
            _ => Info::default(),
        }
    }

    fn operand_ok_for_half(&self, v: V, def_block: &[usize]) -> bool {
        match v {
            V::Const(c) => match self.consts[c as usize].1 {
                Const::Float(bits) => f32_to_f16_checked(bits).is_some(),
                Const::Undef => true,
                _ => false,
            },
            V::Inst(u) => {
                def_block[u as usize] != usize::MAX
                    && self.types[self.insts[u as usize].ty.0 as usize] == TypeDef::Float
            }
            _ => false,
        }
    }

    fn const_to_f16(&mut self, v: V, f16_ty: Ty) -> V {
        let V::Const(c) = v else {
            unreachable!("expected constant operand")
        };
        match self.consts[c as usize].1 {
            Const::Float(bits) => {
                let h = f32_to_f16_checked(bits).expect("checked finite normal/zero f16 constant");
                self.f16(h)
            }
            Const::Undef => self.undef(f16_ty),
            _ => unreachable!("expected float or undef constant"),
        }
    }

    fn has_emitted_low_precision(&self) -> bool {
        let reached = self.reached();
        let live = self.live();
        let is_lp = |ty: Ty| matches!(self.types[ty.0 as usize], TypeDef::Half | TypeDef::Int(16));
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().filter(|&&i| live[i as usize]).chain(&blk.body) {
                let inst = &self.insts[i as usize];
                if is_lp(inst.ty) {
                    return true;
                }
                let mut found = false;
                for_each_operand(&inst.op, |v| {
                    if is_lp(self.type_of(v)) {
                        found = true;
                    }
                });
                if found {
                    return true;
                }
            }
        }
        false
    }

    /// Narrows safe, profitable `f32` ALU chains to native DXIL `half`.
    /// Returns `true` iff the resulting emitted module contains at least one
    /// live `half` or `i16` instruction/operand (requiring `LOW_PRECISION`,
    /// `NATIVE_LOW_PRECISION`, `SFI0` bit 18, and the 16-bit data layout).
    pub(crate) fn narrow_fp16(&mut self, cfg: &Fp16Config<'_>) -> bool {
        if cfg.level == Fp16Level::Off || self.blocks.is_empty() {
            return false;
        }
        let n = self.insts.len();
        let nb = self.blocks.len();
        let (rpo, preds, idom) = self.analyze();
        if rpo.is_empty() {
            return false;
        }

        let mut in_rpo = vec![false; nb];
        let mut loop_header = vec![false; nb];
        let mut def_block = vec![usize::MAX; n];
        let mut is_phi = vec![false; n];
        for &b in &rpo {
            in_rpo[b] = true;
            loop_header[b] = preds[b].iter().any(|&p| dominates(b, p, &idom));
            for &p in &self.blocks[b].phis {
                def_block[p as usize] = b;
                is_phi[p as usize] = true;
            }
            for &i in &self.blocks[b].body {
                def_block[i as usize] = b;
            }
        }

        // Phase 1a: backward taint from strict outputs, branches, discards,
        // texture coords/derivatives, ray queries, quad ops, f64, fdiv,
        // float-to-int casts, and f32->i32 bitcasts.
        let mut tainted = self.strict_fp_insts();
        let mut seeds: Vec<V> = self.class_inputs.clone();
        for &b in &rpo {
            for &i in &self.blocks[b].body {
                let inst = &self.insts[i as usize];
                match &inst.op {
                    Op::Cast(Cast::FpToUi | Cast::FpToSi, x) => seeds.push(*x),
                    Op::Cast(Cast::Bitcast, x)
                        if self.types[self.type_of(*x).0 as usize] == TypeDef::Float =>
                    {
                        seeds.push(*x);
                    }
                    Op::AtomicRmw(_, p, v) => {
                        seeds.push(*p);
                        seeds.push(*v);
                    }
                    Op::CmpXchg(p, e, nv) => {
                        seeds.push(*p);
                        seeds.push(*e);
                        seeds.push(*nv);
                    }
                    Op::Gep(_, p, idxs) => {
                        seeds.push(*p);
                        seeds.extend_from_slice(idxs);
                    }
                    Op::Bin(Bin::SDiv, a, b_op)
                        if self.types[inst.ty.0 as usize] == TypeDef::Float =>
                    {
                        seeds.push(*a);
                        seeds.push(*b_op);
                    }
                    Op::Call(f, args) => {
                        let short = self.dx_short(*f);
                        if short == "discard" {
                            if let Some(&cond) = args.get(1) {
                                seeds.push(cond);
                            }
                        } else if short.starts_with("storeOutput.")
                            || short.starts_with("storeVertexOutput.")
                        {
                            if let Some(&sig_v) = args.get(1)
                                && let Some(sig) = self.int_value(sig_v)
                                && u32::try_from(sig)
                                    .ok()
                                    .is_some_and(|id| cfg.strict_outputs.contains(&id))
                                && let Some(&val) = args.get(4)
                            {
                                seeds.push(val);
                            }
                        } else if short.starts_with("storePrimitiveOutput.")
                            || short.starts_with("sample.")
                            || short.starts_with("sampleBias.")
                            || short.starts_with("sampleGrad.")
                            || short.starts_with("sampleLevel.")
                            || short.starts_with("sampleCmp.")
                            || short.starts_with("sampleCmpLevelZero.")
                            || short.starts_with("textureGather.")
                            || short.starts_with("textureGatherCmp.")
                            || short.starts_with("textureLoad.")
                            || short.starts_with("calculateLOD.")
                            || short.starts_with("atomicBinOp.")
                            || short.starts_with("atomicCompareExchange.")
                            || short.starts_with("rayQuery_")
                            || short.starts_with("quadOp.")
                            || short.starts_with("quadReadLaneAt.")
                            || short.starts_with("makeDouble.")
                            || short.starts_with("splitDouble.")
                            || short == "createHandleFromHeap"
                            || short == "createHandleFromBinding"
                        {
                            if args.len() > 1 {
                                seeds.extend_from_slice(&args[1..]);
                            }
                        } else if short.starts_with("textureStore.") {
                            for &a in args.iter().skip(2).take(3) {
                                seeds.push(a);
                            }
                        } else if short.starts_with("bufferLoad.")
                            || short.starts_with("bufferStore.")
                            || short.starts_with("rawBufferLoad.")
                            || short.starts_with("rawBufferStore.")
                        {
                            for &a in args.iter().skip(2).take(2) {
                                seeds.push(a);
                            }
                        } else if short == "unary.f32"
                            && args
                                .first()
                                .and_then(|&v| self.int_value(v))
                                .is_some_and(|op| op == 22 || (83..=86).contains(&op))
                            && let Some(&x) = args.get(1)
                        {
                            seeds.push(x);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(Term::CondBr(c, _, _)) = self.blocks[b].term {
                seeds.push(c);
            }
        }
        // Walk with a separate visited vec so local guards already marked by
        // `strict_fp_insts` do not truncate backward propagation to their inputs.
        let mut extra_taint = vec![false; n];
        self.backward_cone(&seeds, &mut extra_taint);
        for i in 0..n {
            tainted[i] |= extra_taint[i];
        }

        // Phase 1b: forward taint from screen-space/barycentric inputs and wide
        // integer-to-float casts (stopped at `saturate`).
        let mut fwd_tainted = vec![false; n];
        let is_fwd = |v: V, fwd: &[bool]| matches!(v, V::Inst(u) if fwd[u as usize]);
        for &b in &rpo {
            for &p in &self.blocks[b].phis {
                if !loop_header[b]
                    && let Op::Phi(arms) = &self.insts[p as usize].op
                {
                    fwd_tainted[p as usize] = arms.iter().any(|&(v, _)| is_fwd(v, &fwd_tainted));
                }
            }
            for &i in &self.blocks[b].body {
                let inst = &self.insts[i as usize];
                if self.types[inst.ty.0 as usize] != TypeDef::Float {
                    continue;
                }
                fwd_tainted[i as usize] = match &inst.op {
                    Op::Cast(Cast::UiToFp, x) => self.small_uint_max(*x).is_none(),
                    Op::Cast(Cast::SiToFp, x) => self.small_sint_range(*x).is_none(),
                    Op::Bin(_, a, b_op) | Op::Select(_, a, b_op) => {
                        is_fwd(*a, &fwd_tainted) || is_fwd(*b_op, &fwd_tainted)
                    }
                    Op::Call(f, args) => {
                        let short = self.dx_short(*f);
                        if short == "loadInput.f32" {
                            args.get(1)
                                .and_then(|&v| self.int_value(v))
                                .and_then(|s| u32::try_from(s).ok())
                                .is_some_and(|sig| cfg.strict_inputs.contains(&sig))
                        } else if short == "unary.f32"
                            && args.first().and_then(|&v| self.int_value(v)) == Some(7)
                        {
                            false
                        } else if matches!(
                            short,
                            "unary.f32"
                                | "binary.f32"
                                | "tertiary.f32"
                                | "dot2.f32"
                                | "dot3.f32"
                                | "dot4.f32"
                        ) {
                            args.iter().skip(1).any(|&a| is_fwd(a, &fwd_tainted))
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
            }
        }

        // Phase 2: O(N) RPO interval + provenance analysis.
        let mut infos = vec![Info::default(); n];
        let mut users: Vec<Vec<u32>> = vec![Vec::new(); n];
        let wide_mode = cfg.level == Fp16Level::Wide;

        for &b in &rpo {
            for &p in &self.blocks[b].phis {
                if let Op::Phi(arms) = &self.insts[p as usize].op {
                    for &(v, _) in arms {
                        if let V::Inst(u) = v {
                            users[u as usize].push(p);
                        }
                    }
                }
                if loop_header[b]
                    || self.types[self.insts[p as usize].ty.0 as usize] != TypeDef::Float
                {
                    continue;
                }
                if let Op::Phi(arms) = &self.insts[p as usize].op
                    && !arms.is_empty()
                    && arms.iter().all(|&(_, pb)| in_rpo[pb])
                {
                    let mut range = self.val_info(arms[0].0, &infos).range;
                    let mut all_low = true;
                    let mut all_soft = wide_mode && !tainted[p as usize] && !fwd_tainted[p as usize];
                    let mut any_anchor = false;
                    for &(v, _) in arms {
                        let vi = self.val_info(v, &infos);
                        range = Range::union(range, vi.range);
                        all_low &= vi.low_prec;
                        any_anchor |= vi.soft_anchor;
                        if all_soft {
                            let const_ok = matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Float(bits) if f32_to_f16_checked(bits).is_some()));
                            all_soft &= vi.low_prec
                                || vi.soft_color
                                || const_ok
                                || self.is_cbv_float(v, &tainted, &fwd_tainted);
                        }
                    }
                    let soft_color = all_soft && any_anchor;
                    infos[p as usize] = Info {
                        range,
                        low_prec: all_low,
                        soft_color,
                        soft_anchor: all_low || soft_color,
                    };
                }
            }

            for &i in &self.blocks[b].body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(u) = v {
                        users[u as usize].push(i);
                    }
                });
                let inst = &self.insts[i as usize];
                if self.types[inst.ty.0 as usize] != TypeDef::Float {
                    continue;
                }
                let untainted = !tainted[i as usize] && !fwd_tainted[i as usize];
                let soft_combine = |ops: &[V]| -> bool {
                    if !wide_mode || !untainted || ops.is_empty() {
                        return false;
                    }
                    let mut any_anchor = false;
                    for &v in ops {
                        let vi = self.val_info(v, &infos);
                        any_anchor |= vi.soft_anchor;
                        let const_ok = matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Float(bits) if f32_to_f16_checked(bits).is_some()));
                        if !(vi.low_prec
                            || vi.soft_color
                            || const_ok
                            || self.is_cbv_float(v, &tainted, &fwd_tainted))
                        {
                            return false;
                        }
                    }
                    any_anchor
                };
                let computed = match &inst.op {
                    Op::Cast(Cast::UiToFp, x) => match self.small_uint_max(*x) {
                        Some(hi) => Info {
                            range: Range::exact(0.0, f64::from(hi)),
                            low_prec: true,
                            soft_color: false,
                            soft_anchor: true,
                        },
                        None => Info::default(),
                    },
                    Op::Cast(Cast::SiToFp, x) => match self.small_sint_range(*x) {
                        Some((lo, hi)) => Info {
                            range: Range::exact(lo, hi),
                            low_prec: true,
                            soft_color: false,
                            soft_anchor: true,
                        },
                        None => Info::default(),
                    },
                    Op::Extract(V::Inst(agg), idx) if *idx < 4 => {
                        if let Op::Call(f, _) = &self.insts[*agg as usize].op {
                            let short = self.dx_short(*f);
                            if short.starts_with("sampleCmp.")
                                || short.starts_with("sampleCmpLevelZero.")
                            {
                                Info {
                                    range: Range::exact(0.0, 1.0),
                                    low_prec: true,
                                    soft_color: false,
                                    soft_anchor: true,
                                }
                            } else if wide_mode
                                && untainted
                                && (short == "sample.f32"
                                    || short == "sampleBias.f32"
                                    || short == "sampleGrad.f32"
                                    || short == "sampleLevel.f32"
                                    || (cfg.pixel && short == "textureLoad.f32"))
                            {
                                Info {
                                    range: Range::default(),
                                    low_prec: false,
                                    soft_color: true,
                                    soft_anchor: true,
                                }
                            } else {
                                Info::default()
                            }
                        } else {
                            Info::default()
                        }
                    }
                    Op::Bin(op @ (Bin::Add | Bin::Sub | Bin::Mul), a, b_op) => {
                        let ia = self.val_info(*a, &infos);
                        let ib = self.val_info(*b_op, &infos);
                        let range = match op {
                            Bin::Add => Range::add(ia.range, ib.range),
                            Bin::Sub => Range::sub(ia.range, ib.range),
                            Bin::Mul if a == b_op => Range::sq(ia.range),
                            Bin::Mul => Range::mul(ia.range, ib.range),
                            _ => unreachable!(),
                        };
                        let low_prec = ia.low_prec && ib.low_prec;
                        let soft_color = soft_combine(&[*a, *b_op]);
                        Info {
                            range,
                            low_prec,
                            soft_color,
                            soft_anchor: (low_prec && (ia.soft_anchor || ib.soft_anchor))
                                || soft_color,
                        }
                    }
                    Op::Select(_, t, fv) => {
                        let it = self.val_info(*t, &infos);
                        let ifv = self.val_info(*fv, &infos);
                        let low_prec = it.low_prec && ifv.low_prec;
                        let soft_color = soft_combine(&[*t, *fv]);
                        Info {
                            range: Range::union(it.range, ifv.range),
                            low_prec,
                            soft_color,
                            soft_anchor: (low_prec && (it.soft_anchor || ifv.soft_anchor))
                                || soft_color,
                        }
                    }
                    Op::Call(f, args) => {
                        let short = self.dx_short(*f);
                        let code = args.first().and_then(|&v| self.int_value(v));
                        match (short, code) {
                            ("legacyF16ToF32", Some(131)) => Info {
                                range: Range::exact(-HALF_MAX, HALF_MAX),
                                low_prec: true,
                                soft_color: false,
                                soft_anchor: true,
                            },
                            ("loadInput.f32", _) if self.is_half_load_input(i, cfg.half_inputs) => {
                                Info {
                                    range: Range::exact(-HALF_MAX, HALF_MAX),
                                    low_prec: true,
                                    soft_color: false,
                                    soft_anchor: true,
                                }
                            }
                            ("unary.f32", Some(7)) => Info {
                                range: Range::exact(0.0, 1.0),
                                low_prec: true,
                                soft_color: false,
                                soft_anchor: true,
                            },
                            ("unary.f32", Some(22)) if args.len() == 2 => {
                                if self.val_info(args[1], &infos).range.finite().is_some() {
                                    Info {
                                        range: Range::exact(0.0, 1.0),
                                        low_prec: true,
                                        soft_color: false,
                                        soft_anchor: true,
                                    }
                                } else {
                                    Info::default()
                                }
                            }
                            ("unary.f32", Some(6)) if args.len() == 2 => {
                                let ia = self.val_info(args[1], &infos);
                                let soft_color = soft_combine(&[args[1]]);
                                Info {
                                    range: Range::fabs(ia.range),
                                    low_prec: ia.low_prec,
                                    soft_color,
                                    soft_anchor: ia.soft_anchor || soft_color,
                                }
                            }
                            ("unary.f32", Some(12 | 13)) if args.len() == 2 => {
                                if self.val_info(args[1], &infos).range.finite().is_some() {
                                    Info {
                                        range: Range::exact(-1.0, 1.0),
                                        low_prec: true,
                                        soft_color: false,
                                        soft_anchor: true,
                                    }
                                } else {
                                    Info::default()
                                }
                            }
                            ("unary.f32", Some(21)) if args.len() == 2 => {
                                let ia = self.val_info(args[1], &infos);
                                let range = match ia.range.finite() {
                                    Some((lo, hi)) if hi <= 15.0 => {
                                        let rlo = if lo < -24.0 { 0.0 } else { lo.exp2() };
                                        Range::exact(rlo, hi.exp2())
                                    }
                                    _ => Range::default(),
                                };
                                Info {
                                    range,
                                    low_prec: ia.low_prec && range.fits_half(),
                                    soft_color: false,
                                    soft_anchor: ia.soft_anchor && range.fits_half(),
                                }
                            }
                            ("unary.f32", Some(23)) if args.len() == 2 => {
                                let ia = self.val_info(args[1], &infos);
                                let range = match ia.range.finite() {
                                    Some((lo, hi)) if lo >= 1.0e-3 => {
                                        Range::exact(lo.log2(), hi.log2())
                                    }
                                    _ => Range::default(),
                                };
                                Info {
                                    range,
                                    low_prec: ia.low_prec && range.fits_half(),
                                    soft_color: false,
                                    soft_anchor: ia.soft_anchor && range.fits_half(),
                                }
                            }
                            ("unary.f32", Some(24)) if args.len() == 2 => {
                                let ia = self.val_info(args[1], &infos);
                                let range = match ia.range.finite() {
                                    Some((lo, hi)) if lo >= 0.0 => {
                                        Range::exact(lo.sqrt(), hi.sqrt())
                                    }
                                    _ => Range::default(),
                                };
                                Info {
                                    range,
                                    low_prec: ia.low_prec && range.fits_half(),
                                    soft_color: false,
                                    soft_anchor: ia.soft_anchor && range.fits_half(),
                                }
                            }
                            ("unary.f32", Some(25)) if args.len() == 2 => {
                                let ia = self.val_info(args[1], &infos);
                                let range = match ia.range.finite() {
                                    Some((lo, hi)) if lo >= 1.0e-3 => {
                                        Range::exact(1.0 / hi.sqrt(), 1.0 / lo.sqrt())
                                    }
                                    _ => Range::default(),
                                };
                                Info {
                                    range,
                                    low_prec: ia.low_prec && range.fits_half(),
                                    soft_color: false,
                                    soft_anchor: ia.soft_anchor && range.fits_half(),
                                }
                            }
                            ("unary.f32", Some(26..=29)) if args.len() == 2 => {
                                let ia = self.val_info(args[1], &infos);
                                let range = match ia.range.finite() {
                                    Some((lo, hi)) => Range::exact(lo.floor(), hi.ceil()),
                                    None => Range::default(),
                                };
                                Info {
                                    range,
                                    low_prec: ia.low_prec,
                                    soft_color: false,
                                    soft_anchor: ia.soft_anchor,
                                }
                            }
                            ("binary.f32", Some(op_c @ (35 | 36))) if args.len() == 3 => {
                                let ia = self.val_info(args[1], &infos);
                                let ib = self.val_info(args[2], &infos);
                                let range = if op_c == 35 {
                                    Range::fmax(ia.range, ib.range)
                                } else {
                                    Range::fmin(ia.range, ib.range)
                                };
                                let low_prec =
                                    (ia.low_prec && ib.low_prec) || range.in_bounds(-1.0, 1.0);
                                let soft_color = soft_combine(&[args[1], args[2]]);
                                Info {
                                    range,
                                    low_prec,
                                    soft_color,
                                    soft_anchor: (low_prec && (ia.soft_anchor || ib.soft_anchor))
                                        || range.in_bounds(-1.0, 1.0)
                                        || soft_color,
                                }
                            }
                            ("tertiary.f32", Some(46)) if args.len() == 4 => {
                                let ia = self.val_info(args[1], &infos);
                                let ib = self.val_info(args[2], &infos);
                                let ic = self.val_info(args[3], &infos);
                                let prod = if args[1] == args[2] {
                                    Range::sq(ia.range)
                                } else {
                                    Range::mul(ia.range, ib.range)
                                };
                                let range = Range::add(prod, ic.range);
                                let low_prec = ia.low_prec && ib.low_prec && ic.low_prec;
                                let soft_color = soft_combine(&args[1..4]);
                                Info {
                                    range,
                                    low_prec,
                                    soft_color,
                                    soft_anchor: (low_prec
                                        && (ia.soft_anchor || ib.soft_anchor || ic.soft_anchor))
                                        || soft_color,
                                }
                            }
                            ("dot2.f32", Some(54))
                            | ("dot3.f32", Some(55))
                            | ("dot4.f32", Some(56)) => {
                                let k = (args.len() - 1) / 2;
                                if args.len() == 1 + 2 * k && k >= 2 {
                                    let mut range = Range::exact(0.0, 0.0);
                                    let mut low_prec = true;
                                    let mut any_anchor = false;
                                    for j in 0..k {
                                        let a = args[1 + j];
                                        let b_op = args[1 + k + j];
                                        let ia = self.val_info(a, &infos);
                                        let ib = self.val_info(b_op, &infos);
                                        let prod = if a == b_op {
                                            Range::sq(ia.range)
                                        } else {
                                            Range::mul(ia.range, ib.range)
                                        };
                                        range = Range::add(range, prod);
                                        low_prec &= ia.low_prec && ib.low_prec;
                                        any_anchor |= ia.soft_anchor || ib.soft_anchor;
                                    }
                                    let soft_color = soft_combine(&args[1..]);
                                    Info {
                                        range,
                                        low_prec,
                                        soft_color,
                                        soft_anchor: (low_prec && any_anchor) || soft_color,
                                    }
                                } else {
                                    Info::default()
                                }
                            }
                            _ => Info::default(),
                        }
                    }
                    _ => Info::default(),
                };
                infos[i as usize] = computed;
            }
        }

        // Phase 2b: identify exact console-f16 islands (all operands low_prec,
        // every live user is `legacyF32ToF16` or another island member).
        let mut f16_sink = vec![false; n];
        if self.fast_fp {
            for _ in 0..8 {
                let mut changed = false;
                for &b in rpo.iter().rev() {
                    let iter = self.blocks[b]
                        .body
                        .iter()
                        .rev()
                        .chain(self.blocks[b].phis.iter().rev());
                    for &i in iter {
                        if f16_sink[i as usize]
                            || tainted[i as usize]
                            || fwd_tainted[i as usize]
                            || users[i as usize].is_empty()
                        {
                            continue;
                        }
                        if is_phi[i as usize] && loop_header[b] {
                            continue;
                        }
                        let inst = &self.insts[i as usize];
                        if self.types[inst.ty.0 as usize] != TypeDef::Float {
                            continue;
                        }
                        let is_basic = match &inst.op {
                            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, ..) | Op::Select(..) => true,
                            Op::Phi(arms) => !arms.is_empty() && arms.iter().all(|&(_, pb)| in_rpo[pb]),
                            Op::Call(f, args) => matches!(
                                self.narrow_call_target(*f, args),
                                Some((
                                    "unary.f16",
                                    6 | 7,
                                    _
                                ) | ("binary.f16", 35 | 36, _)
                                    | ("tertiary.f16", 46, _)
                                    | ("dot2.f16" | "dot3.f16" | "dot4.f16", _, _))
                            ),
                            _ => false,
                        };
                        if !is_basic {
                            continue;
                        }
                        let mut ops_ok = true;
                        for_each_float_op(&inst.op, |v| {
                            if !self.operand_ok_for_half(v, &def_block)
                                || (!matches!(v, V::Const(c) if self.consts[c as usize].1 == Const::Undef)
                                    && !self.val_info(v, &infos).low_prec)
                            {
                                ops_ok = false;
                            }
                        });
                        if !ops_ok {
                            continue;
                        }
                        let only_f16_users = users[i as usize].iter().all(|&u| {
                            f16_sink[u as usize] || self.is_legacy_f32_to_f16(u).is_some()
                        });
                        if only_f16_users {
                            f16_sink[i as usize] = true;
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
        }

        // Phase 3a: mark eligible instructions.
        let mut eligible = vec![false; n];
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                if tainted[i as usize] || fwd_tainted[i as usize] {
                    continue;
                }
                if is_phi[i as usize] && loop_header[b] {
                    continue;
                }
                let inst = &self.insts[i as usize];
                if self.types[inst.ty.0 as usize] != TypeDef::Float {
                    continue;
                }
                let mut ops_ok = true;
                let mut all_fit = true;
                for_each_float_op(&inst.op, |v| {
                    if !self.operand_ok_for_half(v, &def_block) {
                        ops_ok = false;
                    } else if !(matches!(v, V::Const(c) if self.consts[c as usize].1 == Const::Undef))
                        && !self.val_info(v, &infos).range.fits_half()
                    {
                        all_fit = false;
                    }
                });
                if !ops_ok {
                    continue;
                }
                let info = infos[i as usize];
                let soft_ok = wide_mode && info.soft_color;
                let sink_ok = f16_sink[i as usize];
                eligible[i as usize] = match &inst.op {
                    Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, ..) => {
                        (all_fit && info.range.fits_half()) || sink_ok || soft_ok
                    }
                    Op::Select(..) => all_fit || sink_ok || soft_ok,
                    Op::Phi(arms) => {
                        !arms.is_empty()
                            && arms.iter().all(|&(_, pb)| in_rpo[pb])
                            && (all_fit || sink_ok || soft_ok)
                    }
                    Op::Call(f, args) => match self.narrow_call_target(*f, args) {
                        Some(("unary.f16", 6, _)) => all_fit || sink_ok || soft_ok,
                        Some(("unary.f16", 7, _)) => {
                            !is_fwd(args[1], &fwd_tainted) && (all_fit || sink_ok || soft_ok)
                        }
                        Some(("unary.f16", 12 | 13, _)) => {
                            self.val_info(args[1], &infos).range.in_bounds(-32.0, 32.0)
                        }
                        Some(("unary.f16", 21, _)) => {
                            self.val_info(args[1], &infos).range.in_bounds(-14.0, 15.0)
                        }
                        Some(("unary.f16", 23 | 25, _)) => {
                            self.val_info(args[1], &infos)
                                .range
                                .in_bounds(1.0e-3, HALF_MAX)
                        }
                        Some(("unary.f16", 24, _)) => {
                            self.val_info(args[1], &infos).range.in_bounds(0.0, HALF_MAX)
                        }
                        Some(("unary.f16", 26..=29, _)) => {
                            let ia = self.val_info(args[1], &infos);
                            ia.low_prec && ia.range.in_bounds(-2048.0, 2048.0)
                        }
                        Some(("binary.f16", 35 | 36, _)) => all_fit || sink_ok || soft_ok,
                        Some(("tertiary.f16", 46, _))
                        | Some(("dot2.f16" | "dot3.f16" | "dot4.f16", _, _)) => {
                            (all_fit && info.range.fits_half()) || sink_ok || soft_ok
                        }
                        _ => false,
                    },
                    _ => false,
                };
            }
        }

        // Phase 3b: connected-component profitability filter (avoid fpext/fptrunc thrashing).
        let mut parent: Vec<u32> = (0..n as u32).collect();
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                if !eligible[i as usize] {
                    continue;
                }
                for_each_float_op(&self.insts[i as usize].op, |v| {
                    if let V::Inst(u) = v
                        && eligible[u as usize]
                    {
                        uf_union(&mut parent, i, u);
                    }
                });
            }
        }
        let mut comps: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                if eligible[i as usize] {
                    let r = uf_find(&mut parent, i);
                    comps.entry(r).or_default().push(i);
                }
            }
        }
        let mut roots: Vec<u32> = comps.keys().copied().collect();
        roots.sort_unstable();

        let mut narrow = vec![false; n];
        let mut any_narrow = false;
        let mut in_conv_set: FxHashSet<u32> = FxHashSet::default();
        let mut free_in_set: FxHashSet<u32> = FxHashSet::default();
        for root in roots {
            let members = &comps[&root];
            let mut compute_ops = 0usize;
            let mut out_convs = 0usize;
            let mut free_out = 0usize;
            let mut clamp_cost = 0usize;
            let mut has_low_io = false;
            in_conv_set.clear();
            free_in_set.clear();

            for &i in members {
                compute_ops += self.op_weight(i);
                for_each_float_op(&self.insts[i as usize].op, |v| {
                    let V::Inst(u) = v else {
                        return;
                    };
                    if eligible[u as usize] {
                        return;
                    }
                    if self.fast_fp && self.is_legacy_f16_to_f32(u).is_some() {
                        has_low_io = true;
                        if users[u as usize]
                            .iter()
                            .all(|&usr| eligible[usr as usize] && uf_find(&mut parent, usr) == root)
                        {
                            free_in_set.insert(u);
                        }
                    } else {
                        if self.is_half_load_input(u, cfg.half_inputs) {
                            has_low_io = true;
                        }
                        in_conv_set.insert(u);
                    }
                });

                let mut any_ext = false;
                let mut any_leg_out = false;
                for &usr in &users[i as usize] {
                    if eligible[usr as usize] {
                        continue;
                    }
                    if self.fast_fp && self.is_legacy_f32_to_f16(usr).is_some() {
                        any_leg_out = true;
                        has_low_io = true;
                    } else {
                        any_ext = true;
                    }
                }
                if any_ext {
                    out_convs += 1;
                } else if any_leg_out {
                    free_out += 1;
                }
                if (any_ext || any_leg_out)
                    && wide_mode
                    && infos[i as usize].soft_color
                    && !infos[i as usize].range.fits_half()
                {
                    clamp_cost += 2;
                }
            }

            let conv_cost = in_conv_set.len() + out_convs + clamp_cost;
            let free_saved = free_in_set.len() + free_out;
            let profitable = if compute_ops == 1 {
                has_low_io && conv_cost == 0 && free_saved >= 1
            } else {
                compute_ops >= 2 && compute_ops + free_saved >= conv_cost
            };
            if profitable {
                for &i in members {
                    narrow[i as usize] = true;
                }
                any_narrow = true;
            }
        }
        if !any_narrow {
            return false;
        }

        // Phase 4: rewrite narrowed instructions to `half` with deduplicated,
        // SSA-dominating boundary conversions and zero-cost legacy f16 folding.
        let mut folded_leg_out = vec![false; n];
        let mut folded_pairs: Vec<(u32, u32)> = Vec::new();
        if self.fast_fp {
            for &b in &rpo {
                for &k in &self.blocks[b].body {
                    if let Some(V::Inst(src)) = self.is_legacy_f32_to_f16(k)
                        && narrow[src as usize]
                    {
                        folded_leg_out[k as usize] = true;
                        folded_pairs.push((k, src));
                    }
                }
            }
        }

        let f16_ty = self.half();
        let f32_ty = self.float();
        let i16_ty = self.int(16);
        let i32_ty = self.int(32);

        let mut trunc_map: Vec<Option<V>> = vec![None; n];
        let mut clamp_map: Vec<Option<V>> = vec![None; n];
        let mut ext_map: Vec<Option<V>> = vec![None; n];
        let mut after_phis: Vec<Vec<u32>> = vec![Vec::new(); nb];
        let mut before_inst: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut after_inst: FxHashMap<u32, Vec<u32>> = FxHashMap::default();

        // Collect all non-narrowed instruction inputs and narrowed outputs first.
        let mut need_trunc: Vec<u32> = Vec::new();
        let mut need_ext: Vec<u32> = Vec::new();
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                if !narrow[i as usize] {
                    continue;
                }
                for_each_float_op(&self.insts[i as usize].op, |v| {
                    if let V::Inst(u) = v
                        && !narrow[u as usize]
                    {
                        need_trunc.push(u);
                    }
                });
                if users[i as usize]
                    .iter()
                    .any(|&usr| !narrow[usr as usize] && !folded_leg_out[usr as usize])
                {
                    need_ext.push(i);
                }
            }
        }

        for u in need_trunc {
            if trunc_map[u as usize].is_some() {
                continue;
            }
            let h_val = if self.fast_fp
                && let Some(raw_bits) = self.is_legacy_f16_to_f32(u)
                && self.type_of(raw_bits) == i32_ty
            {
                let tr = push_detached(&mut self.insts, i16_ty, Op::Cast(Cast::Trunc, raw_bits));
                let bc =
                    push_detached(&mut self.insts, f16_ty, Op::Cast(Cast::Bitcast, V::Inst(tr)));
                append_after(u, tr, &def_block, &is_phi, &mut after_phis, &mut after_inst);
                append_after(u, bc, &def_block, &is_phi, &mut after_phis, &mut after_inst);
                V::Inst(bc)
            } else {
                let tr =
                    push_detached(&mut self.insts, f16_ty, Op::Cast(Cast::FpTrunc, V::Inst(u)));
                append_after(u, tr, &def_block, &is_phi, &mut after_phis, &mut after_inst);
                V::Inst(tr)
            };
            trunc_map[u as usize] = Some(h_val);
        }

        let get_clamped = |m: &mut Module,
                           id: u32,
                           clamp_map: &mut [Option<V>],
                           after_phis: &mut [Vec<u32>],
                           after_inst: &mut FxHashMap<u32, Vec<u32>>|
         -> V {
            if let Some(v) = clamp_map[id as usize] {
                return v;
            }
            let out = if wide_mode
                && infos[id as usize].soft_color
                && !infos[id as usize].range.fits_half()
            {
                let f_bin = m.fp16_dx_func("binary.f16", f16_ty, f16_ty, 2);
                let op_min = m.i32(36);
                let op_max = m.i32(35);
                let hi = m.f16(HALF_MAX_BITS);
                let lo = m.f16(HALF_NEG_MAX_BITS);
                let c1 = push_detached(
                    &mut m.insts,
                    f16_ty,
                    Op::Call(f_bin, vec![op_min, V::Inst(id), hi]),
                );
                let c2 = push_detached(
                    &mut m.insts,
                    f16_ty,
                    Op::Call(f_bin, vec![op_max, V::Inst(c1), lo]),
                );
                append_after(id, c1, &def_block, &is_phi, after_phis, after_inst);
                append_after(id, c2, &def_block, &is_phi, after_phis, after_inst);
                V::Inst(c2)
            } else {
                V::Inst(id)
            };
            clamp_map[id as usize] = Some(out);
            out
        };

        for i in need_ext {
            if ext_map[i as usize].is_some() {
                continue;
            }
            let src = get_clamped(self, i, &mut clamp_map, &mut after_phis, &mut after_inst);
            let ex = push_detached(&mut self.insts, f32_ty, Op::Cast(Cast::FpExt, src));
            append_after(i, ex, &def_block, &is_phi, &mut after_phis, &mut after_inst);
            ext_map[i as usize] = Some(V::Inst(ex));
        }

        for (k, src_id) in folded_pairs {
            let src = get_clamped(self, src_id, &mut clamp_map, &mut after_phis, &mut after_inst);
            let bc = push_detached(&mut self.insts, i16_ty, Op::Cast(Cast::Bitcast, src));
            before_inst.entry(k).or_default().push(bc);
            self.insts[k as usize].op = Op::Cast(Cast::ZExt, V::Inst(bc));
        }

        let map_f16 = |m: &mut Module, v: V| -> V {
            match v {
                V::Inst(u) if narrow[u as usize] => V::Inst(u),
                V::Inst(u) => trunc_map[u as usize].expect("inserted fptrunc/bitcast"),
                V::Const(_) => m.const_to_f16(v, f16_ty),
                _ => unreachable!("unexpected float operand"),
            }
        };

        for &b in &rpo {
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for i in ids {
                if !narrow[i as usize] {
                    continue;
                }
                let old_op = self.insts[i as usize].op.clone();
                let new_op = match old_op {
                    Op::Bin(op, a, b_op) => Op::Bin(op, map_f16(self, a), map_f16(self, b_op)),
                    Op::Select(c, t, fv) => Op::Select(c, map_f16(self, t), map_f16(self, fv)),
                    Op::Phi(arms) => Op::Phi(
                        arms.into_iter()
                            .map(|(v, pb)| (map_f16(self, v), pb))
                            .collect(),
                    ),
                    Op::Call(f, args) => {
                        let (target, _, arity) = self
                            .narrow_call_target(f, &args)
                            .expect("eligible dx.op.f32 call");
                        let nf = self.fp16_dx_func(target, f16_ty, f16_ty, arity);
                        let mut new_args = Vec::with_capacity(args.len());
                        new_args.push(args[0]);
                        for &a in args.iter().skip(1) {
                            new_args.push(map_f16(self, a));
                        }
                        Op::Call(nf, new_args)
                    }
                    _ => unreachable!("unexpected narrowed op"),
                };
                self.insts[i as usize].ty = f16_ty;
                self.insts[i as usize].op = new_op;
            }
        }

        // Update remaining original (non-narrowed, non-folded) instructions to
        // read the widened `fpext` values of any narrowed operand.
        let orig_n = n as u32;
        for &b in &rpo {
            for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                if id >= orig_n || narrow[id as usize] || folded_leg_out[id as usize] {
                    continue;
                }
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = *v
                        && u < orig_n
                        && let Some(ext) = ext_map[u as usize]
                    {
                        *v = ext;
                    }
                });
            }
        }

        // Splice newly created conversions/clamps into block bodies.
        for &b in &rpo {
            let old = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old.len() + after_phis[b].len());
            new_body.extend_from_slice(&after_phis[b]);
            for id in old {
                if let Some(pre) = before_inst.get(&id) {
                    new_body.extend_from_slice(pre);
                }
                new_body.push(id);
                if let Some(post) = after_inst.get(&id) {
                    new_body.extend_from_slice(post);
                }
            }
            self.blocks[b].body = new_body;
        }

        // Drop dead `legacyF16ToF32` instructions, unreachable blocks, and any
        // `dx.op.*.f32` declarations whose last call was rewritten to `.f16`.
        self.drop_dead();
        self.has_emitted_low_precision()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::{Shader, flags};
    use crate::{Container, FourCC};

    fn sfi0_of(dxbc: &[u8]) -> u64 {
        let c = Container::parse(dxbc).expect("valid DXBC");
        let bytes = c.part(FourCC::SFI0).expect("SFI0 part").data;
        u64::from_le_bytes(bytes[..8].try_into().unwrap())
    }

    #[test]
    fn env_parsing_and_stage_precedence() {
        assert_eq!(parse_level(None), None);
        assert_eq!(parse_level(Some("0")), Some(Fp16Level::Off));
        assert_eq!(parse_level(Some("OFF")), Some(Fp16Level::Off));
        assert_eq!(parse_level(Some("1")), Some(Fp16Level::Safe));
        assert_eq!(parse_level(Some("safe")), Some(Fp16Level::Safe));
        assert_eq!(parse_level(Some("2")), Some(Fp16Level::Wide));
        assert_eq!(parse_level(Some("wide")), Some(Fp16Level::Wide));
        assert_eq!(parse_level(Some("bogus")), None);

        assert_eq!(resolve_level(None, None), Fp16Level::Off);
        assert_eq!(resolve_level(Some(Fp16Level::Safe), None), Fp16Level::Safe);
        assert_eq!(
            resolve_level(Some(Fp16Level::Wide), Some(Fp16Level::Off)),
            Fp16Level::Off
        );
        assert_eq!(
            resolve_level(Some(Fp16Level::Off), Some(Fp16Level::Safe)),
            Fp16Level::Safe
        );
    }

    #[test]
    fn f32_to_f16_checked_handles_edges_and_rejects_epsilons() {
        assert_eq!(f32_to_f16_checked(0x0000_0000), Some(0x0000));
        assert_eq!(f32_to_f16_checked(0x8000_0000), Some(0x8000));
        assert_eq!(f32_to_f16_checked(0x3880_0000), Some(0x0400)); // 2^-14
        assert_eq!(f32_to_f16_checked(0.5f32.to_bits()), Some(0x3800));
        assert_eq!(f32_to_f16_checked(1.0f32.to_bits()), Some(0x3C00));
        assert_eq!(f32_to_f16_checked((-1.0f32).to_bits()), Some(0xBC00));
        assert_eq!(f32_to_f16_checked(65_504.0f32.to_bits()), Some(0x7BFF));
        // Round-to-nearest-even ties.
        assert_eq!(f32_to_f16_checked(0x3F80_1000), Some(0x3C00));
        assert_eq!(f32_to_f16_checked(0x3F80_3000), Some(0x3C02));
        // Tiny epsilons, subnormals, overflow, Inf, NaN stay f32.
        assert_eq!(f32_to_f16_checked(1.0e-6f32.to_bits()), None);
        assert_eq!(f32_to_f16_checked(0x387F_FFFF), None);
        assert_eq!(f32_to_f16_checked(65_505.0f32.to_bits()), None);
        assert_eq!(f32_to_f16_checked(f32::INFINITY.to_bits()), None);
        assert_eq!(f32_to_f16_checked(f32::NAN.to_bits()), None);
    }

    #[test]
    fn safe_mode_narrows_legacy_f16_chain_and_sets_sfi0() {
        let mut s = Shader::new(false);
        s.threads = Some([32, 1, 1]);
        s.m.set_fp16_override(Fp16Level::Safe);
        let b = s.entry;
        let uav = s.root_uav_handle(0);
        let zero = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let four = s.m.i32(4);
        let mask = s.m.i8(1);
        let res_i32 = s.m.named_struct(
            "dx.types.ResRet.i32",
            vec![s.t.i32, s.t.i32, s.t.i32, s.t.i32, s.t.i32],
        );
        let ld = s.op(
            b,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            res_i32,
            139,
            &[uav, zero, undef, mask, four],
        );
        let raw = s.m.extract(b, ld, 0);
        let f32t = s.t.f32;
        let i32t = s.t.i32;
        let voidt = s.t.void;
        let x = s.op(b, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[raw]);
        let half_k = s.m.f32(0.5f32.to_bits());
        let qtr_k = s.m.f32(0.25f32.to_bits());
        let fmad = s.op(
            b,
            "tertiary.f32",
            Attr::ReadNone,
            f32t,
            46,
            &[x, half_k, qtr_k],
        );
        let sat = s.op(b, "unary.f32", Attr::ReadNone, f32t, 7, &[fmad]);
        let packed = s.op(b, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[sat]);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, zero, undef, packed, undef, undef, undef, mask, four],
        );
        s.m.terminate(b, Term::Ret);
        let dxbc = s.finish();
        assert_ne!(sfi0_of(&dxbc) & 0x4_0000, 0);
    }

    #[test]
    fn keeps_strict_position_uv_branch_sdiv_and_isolated_op_fp32() {
        let mut s = Shader::new(true);
        s.inputs.push(crate::emit::container::SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 1,
            half: false,
        });
        s.outputs.push(crate::emit::container::SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 1,
            half: false,
        });
        s.m.set_fp16_override(Fp16Level::Safe);
        let b = s.entry;
        let zero = s.m.i32(0);
        let col = s.m.i8(0);
        let undef = s.m.undef(s.t.i32);
        let f32t = s.t.f32;
        let voidt = s.t.void;
        let pos_x = s.op(
            b,
            "loadInput.f32",
            Attr::ReadNone,
            f32t,
            4,
            &[zero, zero, col, undef],
        );
        let k2 = s.m.f32(2.0f32.to_bits());
        let k1 = s.m.f32(1.0f32.to_bits());
        let scaled = s.m.bin(b, Bin::Mul, pos_x, k2);
        let sat = s.op(b, "unary.f32", Attr::ReadNone, f32t, 7, &[scaled]);
        // Only a single f32 add after saturate -> rejected by chain length >= 2.
        let plus = s.m.bin(b, Bin::Add, sat, k1);
        s.op(
            b,
            "storeOutput.f32",
            Attr::NoUnwind,
            voidt,
            5,
            &[zero, zero, col, plus],
        );
        s.m.terminate(b, Term::Ret);
        let dxbc = s.finish();
        assert_eq!(sfi0_of(&dxbc) & 0x4_0000, 0);
        assert_eq!(flags::LOW_PRECISION | flags::NATIVE_LOW_PRECISION, 0x0080_0020);
    }

    #[test]
    fn vertex_stage_stays_fp32_even_with_override() {
        let mut s = Shader::new(false);
        s.outputs.push(crate::emit::container::SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 1,
            half: false,
        });
        s.m.set_fp16_override(Fp16Level::Wide);
        let b = s.entry;
        let zero = s.m.i32(0);
        let col = s.m.i8(0);
        let k = s.m.f32(0.5f32.to_bits());
        let voidt = s.t.void;
        s.op(
            b,
            "storeOutput.f32",
            Attr::NoUnwind,
            voidt,
            5,
            &[zero, zero, col, k],
        );
        s.m.terminate(b, Term::Ret);
        let dxbc = s.finish();
        assert_eq!(sfi0_of(&dxbc) & 0x4_0000, 0);
    }

    #[test]
    fn loop_header_phi_stays_fp32_while_diamond_phi_narrows() {
        let mut m = Module::default();
        m.set_fast_fp(true);
        let f32t = m.float();
        let i32t = m.int(32);
        let voidt = m.void();
        let fty = m.func_ty(voidt, vec![]);
        m.ptr(fty);
        let _ = m.function("main", fty, None, true);
        let entry = m.new_block();
        let hdr = m.new_block();
        let exit = m.new_block();
        let k0 = m.f32(0.0f32.to_bits());
        let k1 = m.f32(1.0f32.to_bits());
        let c_true = m.bool(true);
        m.terminate(entry, Term::Br(hdr));
        let acc = m.phi(hdr, f32t);
        let next = m.bin(hdr, Bin::Add, acc, k1);
        let _ = m.cast(hdr, Cast::FpToUi, next, i32t);
        m.terminate(hdr, Term::CondBr(c_true, hdr, exit));
        m.set_phi(acc, vec![(k0, entry), (next, hdr)]);
        m.terminate(exit, Term::Ret);

        let cfg = Fp16Config {
            level: Fp16Level::Safe,
            pixel: true,
            strict_outputs: &[],
            strict_inputs: &[],
            half_inputs: &[],
        };
        assert!(!m.narrow_fp16(&cfg));
        let V::Inst(acc_id) = acc else { unreachable!() };
        assert_eq!(m.types[m.insts[acc_id as usize].ty.0 as usize], TypeDef::Float);

        // Non-loop diamond phi over bounded legacy f16 values narrows cleanly.
        let mut s = Shader::new(false);
        s.threads = Some([32, 1, 1]);
        s.m.set_fp16_override(Fp16Level::Safe);
        let e = s.entry;
        let left = s.m.new_block();
        let right = s.m.new_block();
        let join = s.m.new_block();
        let uav = s.root_uav_handle(0);
        let zero = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let four = s.m.i32(4);
        let mask = s.m.i8(1);
        let res_i32 = s.m.named_struct(
            "dx.types.ResRet.i32",
            vec![s.t.i32, s.t.i32, s.t.i32, s.t.i32, s.t.i32],
        );
        let ld = s.op(
            e,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            res_i32,
            139,
            &[uav, zero, undef, mask, four],
        );
        let raw = s.m.extract(e, ld, 0);
        let cond = s.m.cmp(e, super::super::pred::NE, raw, zero);
        let (f32t, i32t, voidt) = (s.t.f32, s.t.i32, s.t.void);
        let x = s.op(e, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[raw]);
        s.m.terminate(e, Term::CondBr(cond, left, right));
        let kh = s.m.f32(0.5f32.to_bits());
        let kq = s.m.f32(0.25f32.to_bits());
        let lv = s.m.bin(left, Bin::Mul, x, kh);
        s.m.terminate(left, Term::Br(join));
        let rv = s.m.bin(right, Bin::Mul, x, kq);
        s.m.terminate(right, Term::Br(join));
        let phi = s.m.phi(join, f32t);
        s.m.set_phi(phi, vec![(lv, left), (rv, right)]);
        let packed = s.op(join, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[phi]);
        s.op(
            join,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, zero, undef, packed, undef, undef, undef, mask, four],
        );
        s.m.terminate(join, Term::Ret);
        let dxbc = s.finish();
        assert_ne!(sfi0_of(&dxbc) & 0x4_0000, 0);
    }

    #[test]
    fn one_arg_dx_op_does_not_panic_in_legacy_checks() {
        let mut s = Shader::new(true);
        s.m.set_fast_fp(true);
        let b = s.entry;
        let i1t = s.m.int(1);
        let helper = s.op(b, "isHelperLane.i1", Attr::ReadNone, i1t, 221, &[]);
        s.m.terminate(b, Term::Ret);
        let V::Inst(id) = helper else { unreachable!() };
        assert_eq!(s.m.is_legacy_f16_to_f32(id), None);
        assert_eq!(s.m.is_legacy_f32_to_f16(id), None);
        for level in [Fp16Level::Safe, Fp16Level::Wide] {
            let cfg = Fp16Config {
                level,
                pixel: true,
                strict_outputs: &[],
                strict_inputs: &[],
                half_inputs: &[],
            };
            assert!(!s.m.narrow_fp16(&cfg));
        }
    }
}
