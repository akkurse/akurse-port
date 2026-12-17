//! Opt-in Turing-tuned register-pressure relief (`LARP_REG_PRESSURE_OPT=1`).
//!
//! Stock `opt_config_for` gates cross-block sinking and rematerialization on
//! `self.gfx_reg()` (pixel shaders only), leaves `Auto` `Balanced` with
//! `SinkRematMode::None` on compute/mesh/vertex shaders, picks `Auto` thresholds
//! (`64`/`84` live scalars) only before CSE/LICM/descriptor hoisting, and skips
//! intra-block sinking on every `Auto` shader.
//!
//! When `LARP_REG_PRESSURE_OPT=1` is set (default off):
//! 1. `Auto` profile selection uses Turing-calibrated thresholds (`56`/`64` live
//!    scalars, matching TU116's 64-reg 100%-occupancy plateau) and enables
//!    `CrossBlockRematAndIntraBlock` across all shader stages.
//! 2. After the main optimization loop, `run_reg_pressure_opt` runs strictly
//!    semantics-preserving lifetime compression gated on post-opt peak liveness:
//!    - trivial single-value PHI folding (collapsing PHIs exposed after late
//!      passes run without `FOLD`),
//!    - paired rematerialization of `extractvalue(cbufferLoadLegacy(singleton, k))`
//!      so constant-row CBV loads stay adjacent to uses without stretching
//!      `CBufRet` aggregates,
//!    - cross-block LCA sinking with `i1` width guarding (never trading a 1-bit
//!      predicate for an un-live 32-bit operand) and singleton constant-row CBV
//!      sinking into loops,
//!    - expanded cheap/zero-cycle rematerialization (including `FAbs`, `Saturate`,
//!      `FMax`/`FMin`, `FMad`, `Ibfe`/`Ubfe`, `Cmp`, `Select`, `i1` ops, and a
//!      higher clone budget for zero-operand constant `getelementptr`s),
//!    - exact intra-block sink-to-first-use checking `body[target..]` (fixing
//!      the `body[idx + 1..]` over-approximation in `sink_and_rematerialize`
//!      that extended operands whose last use fell before `target`).

use super::{
    Bin, Cast, DEAD, Effect, FxHashMap, Inst, Module, Op, OptConfig, SinkRematMode, Term, Tree,
    TypeDef, V, for_each_operand, map_operands, resolve,
};

/// Post-opt live-scalar threshold above which cross-block and intra-block
/// sinking run.
const SINK_THRESHOLD: usize = 48;

/// Post-opt live-scalar threshold above which rematerialization and
/// into-loop sinking of zero/one-cycle ops run (Turing 64 regs/thread = 32
/// warps/SM; >64 drops occupancy to 28 warps/SM).
const REMAT_THRESHOLD: usize = 64;

/// Ceiling at or above which `schedule_reads` hoisting is suppressed under
/// `LARP_REG_PRESSURE_OPT=1` so read hoisting cannot push a relieved block back
/// across the 64-register occupancy cliff.
pub(super) const SCHEDULE_CEIL: usize = 60;

const MAX_CBUF_CLONES: usize = 32;
const MAX_ZERO_OP_TINY_CLONES: usize = 256;
const MAX_TINY_CLONES: usize = 48;
const MAX_CHEAP_CLONES: usize = 12;
const MAX_INTRA_BLOCK_LEN: usize = 4096;

fn parse_opt_in(value: &str) -> bool {
    let v = value.trim();
    v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
}

/// Whether `LARP_REG_PRESSURE_OPT` is enabled (opt-in, default off).
pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_REG_PRESSURE_OPT")
            .ok()
            .as_deref()
            .is_some_and(parse_opt_in)
    })
}

#[inline]
fn bit_is_set(bits: &[u64], base: usize, idx: u32) -> bool {
    idx != u32::MAX && (bits[base + (idx as usize) / 64] & (1u64 << (idx & 63))) != 0
}

fn collect_use_blocks(m: &Module, tree: &Tree, ni: usize) -> (Vec<bool>, Vec<Vec<usize>>) {
    let mut used_in_phi = vec![false; ni];
    let mut use_blocks: Vec<Vec<usize>> = vec![Vec::new(); ni];
    for &b in &tree.order {
        for &p in &m.blocks[b].phis {
            if let Op::Phi(incoming) = &m.insts[p as usize].op {
                for &(v, _) in incoming {
                    if let V::Inst(u) = v
                        && (u as usize) < ni
                    {
                        used_in_phi[u as usize] = true;
                    }
                }
            }
        }
        for &id in &m.blocks[b].body {
            for_each_operand(&m.insts[id as usize].op, |v| {
                if let V::Inst(u) = v
                    && (u as usize) < ni
                {
                    let blks = &mut use_blocks[u as usize];
                    if blks.last() != Some(&b) {
                        blks.push(b);
                    }
                }
            });
        }
        if let Some(Term::CondBr(V::Inst(u), _, _)) = m.blocks[b].term
            && (u as usize) < ni
        {
            let blks = &mut use_blocks[u as usize];
            if blks.last() != Some(&b) {
                blks.push(b);
            }
        }
    }
    (used_in_phi, use_blocks)
}

impl Module {
    /// Turing-calibrated `OptProfile::Auto` selection applied when
    /// `LARP_REG_PRESSURE_OPT=1`.
    pub(super) fn turing_auto_opt_config(&self, passes: u32) -> OptConfig {
        use crate::emit::by_hash::OptProfile;
        const HIGH_PRESSURE_LIVE: usize = 56;
        const HIGH_PRESSURE_INV_HANDLES: usize = 6;
        const VERY_HIGH_PRESSURE_LIVE: usize = 64;
        const LOW_PRESSURE_WIDE_MAX: usize = 48;
        let resolved = if passes & DEAD != 0 && !self.blocks.is_empty() {
            let peak = self.peak_live_scalars();
            let inv = self.count_invariant_heap_handles();
            if peak >= VERY_HIGH_PRESSURE_LIVE
                || (peak >= HIGH_PRESSURE_LIVE && inv >= HIGH_PRESSURE_INV_HANDLES)
            {
                OptProfile::Balanced
            } else if peak < LOW_PRESSURE_WIDE_MAX {
                OptProfile::WideLoads
            } else {
                OptProfile::Standard
            }
        } else {
            OptProfile::Standard
        };
        if resolved == OptProfile::Balanced {
            OptConfig {
                sink_remat: SinkRematMode::CrossBlockRematAndIntraBlock,
                ..self.opt_config_of(resolved)
            }
        } else {
            self.opt_config_of(resolved)
        }
    }

    /// Runs the full post-optimization register-pressure relief pipeline.
    pub(super) fn run_reg_pressure_opt(&mut self, fold_phis: bool) {
        if self.blocks.is_empty() {
            return;
        }
        let tree = self.dominator_tree();
        let folded = fold_phis && self.fold_trivial_phis(&tree);
        let initial_peak = self.compute_liveness_info(&tree).5;
        if initial_peak < SINK_THRESHOLD {
            if folded {
                self.drop_dead();
            }
            return;
        }
        let loop_depth = self.loop_depths(&tree);
        let mut need_dce = folded;
        if initial_peak >= REMAT_THRESHOLD && self.remat_const_cbuf_extracts(&tree) {
            let effects = self.effects();
            let _ = self.drop_dead_insts(&effects);
            need_dce = true;
        }
        if self.sink_cross_block_turing(&tree, &loop_depth, 4) {
            need_dce = true;
        }
        if initial_peak >= REMAT_THRESHOLD && self.remat_cheap_turing(&tree, &loop_depth, 3) {
            let effects = self.effects();
            let _ = self.drop_dead_insts(&effects);
            let _ = self.sink_cross_block_turing(&tree, &loop_depth, 2);
            need_dce = true;
        }
        if need_dce {
            self.drop_dead();
        }
        self.sink_intra_block_exact(&tree);
    }

    fn is_singleton_const_cbuf(&self, id: u32) -> bool {
        if !self.is_const_cbuf_load(id) {
            return false;
        }
        let Op::Call(_, ref args) = self.insts[id as usize].op else {
            return false;
        };
        args.get(1)
            .is_some_and(|&hdl| self.singleton_binding(hdl).is_some())
    }

    fn is_turing_tiny_remat(&self, effects: &[Effect], id: u32) -> bool {
        if !self.is_sinkable_pure(effects, id) {
            return false;
        }
        let inst = &self.insts[id as usize];
        match &inst.op {
            Op::Gep(..) => true,
            Op::Cast(
                Cast::Bitcast
                | Cast::Trunc
                | Cast::ZExt
                | Cast::SExt
                | Cast::FpToUi
                | Cast::FpToSi
                | Cast::UiToFp
                | Cast::SiToFp,
                _,
            ) => true,
            Op::Bin(Bin::Sub, a, _)
                if matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                    && self.f32_value(*a) == Some(0.0) =>
            {
                true
            }
            Op::Bin(
                Bin::Add
                | Bin::Sub
                | Bin::Or
                | Bin::And
                | Bin::Xor
                | Bin::Shl
                | Bin::LShr
                | Bin::AShr,
                a,
                b,
            ) if self.int_bits(inst.ty).is_some() => {
                self.int_k(*a).is_some() || self.int_k(*b).is_some() || a == b
            }
            Op::Cmp(_, a, b) => !matches!(a, V::Inst(_)) || !matches!(b, V::Inst(_)) || a == b,
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let opcode = args.first().and_then(|&v| self.int_value(v));
                match (name, args.len(), opcode) {
                    // 6 = FAbs, 7 = Saturate (0-cycle modifiers on Turing).
                    ("dx.op.unary.f32", 2, Some(6 | 7)) => true,
                    // 35 = FMax, 36 = FMin with an immediate operand.
                    ("dx.op.binary.f32", 3, Some(35 | 36)) => {
                        !matches!(args[1], V::Inst(_)) || !matches!(args[2], V::Inst(_))
                    }
                    // 37..=40 = IMax, IMin, UMax, UMin with an immediate operand.
                    ("dx.op.binary.i32", 3, Some(37..=40)) => {
                        self.int_k(args[1]).is_some() || self.int_k(args[2]).is_some()
                    }
                    // 51 = Ibfe, 52 = Ubfe with constant width and offset.
                    ("dx.op.tertiary.i32", 4, Some(51 | 52)) => {
                        self.int_k(args[1]).is_some() && self.int_k(args[2]).is_some()
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn is_turing_cheap_remat(&self, effects: &[Effect], id: u32) -> bool {
        if self.is_turing_tiny_remat(effects, id) {
            return true;
        }
        if !self.is_sinkable_pure(effects, id) {
            return false;
        }
        let inst = &self.insts[id as usize];
        match &inst.op {
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, ..)
                if matches!(self.types[inst.ty.0 as usize], TypeDef::Float) =>
            {
                true
            }
            Op::Bin(
                Bin::Add
                | Bin::Sub
                | Bin::Or
                | Bin::And
                | Bin::Xor
                | Bin::Shl
                | Bin::LShr
                | Bin::AShr,
                ..,
            ) if self.int_bits(inst.ty).is_some() => true,
            Op::Cmp(..) | Op::Select(..) => true,
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let opcode = args.first().and_then(|&v| self.int_value(v));
                matches!(
                    (name, args.len(), opcode),
                    ("dx.op.binary.f32", 3, Some(35 | 36))
                        | ("dx.op.binary.i32", 3, Some(37..=40))
                        | ("dx.op.tertiary.f32", 4, Some(46))
                )
            }
            _ => false,
        }
    }

    /// Collapses single-value PHIs (ignoring self-references), catching trivial
    /// joins left behind after late passes run without `FOLD`.
    fn fold_trivial_phis(&mut self, tree: &Tree) -> bool {
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        let mut again = true;
        while again {
            again = false;
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut one = None;
                    let mut same = true;
                    for &(v, _) in incoming {
                        let v = resolve(&repl, v);
                        if v == V::Inst(p) {
                            continue;
                        }
                        match one {
                            None => one = Some(v),
                            Some(o) if o == v => {}
                            Some(_) => {
                                same = false;
                                break;
                            }
                        }
                    }
                    if let (true, Some(v)) = (same, one) {
                        repl[p as usize] = Some(v);
                        again = true;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.rewrite_values(&repl);
        }
        changed
    }

    /// Rematerializes `extractvalue(cbufferLoadLegacy(singleton, const_row), lane)`
    /// together with its enclosing `cbufferLoadLegacy` (deduplicated per
    /// `(use_block, src_load)`) when the extracted scalar crosses a
    /// high-pressure block. Constant-row singleton CBV reads map to inline
    /// constant-bank operands / `ULDC` on Turing and do not extend register
    /// lifetimes or strand `CBufRet` aggregates.
    fn remat_const_cbuf_extracts(&mut self, tree: &Tree) -> bool {
        let (cross_idx, words, live_in, _, peak_in_blk, cur_peak) =
            self.compute_liveness_info(tree);
        if cur_peak < REMAT_THRESHOLD || words == 0 {
            return false;
        }
        let ni = self.insts.len();
        let nb = self.blocks.len();
        let mut def_blk = vec![usize::MAX; ni];
        for &b in &tree.order {
            for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                if (id as usize) < ni {
                    def_blk[id as usize] = b;
                }
            }
        }
        let (used_in_phi, use_blocks) = collect_use_blocks(self, tree, ni);
        let mut candidates: Vec<(u32, u32, u32, Vec<usize>)> = Vec::new();
        for &b in &tree.order {
            for &id in &self.blocks[b].body {
                if (id as usize) >= ni || used_in_phi[id as usize] {
                    continue;
                }
                let Op::Extract(V::Inst(src), lane) = self.insts[id as usize].op else {
                    continue;
                };
                if !self.is_singleton_const_cbuf(src) {
                    continue;
                }
                let uci = cross_idx[id as usize];
                if uci == u32::MAX {
                    continue;
                }
                let other_ubs: Vec<usize> = use_blocks[id as usize]
                    .iter()
                    .copied()
                    .filter(|&ub| ub != b)
                    .collect();
                if other_ubs.is_empty() || other_ubs.len() > MAX_CBUF_CLONES {
                    continue;
                }
                let hits_high = tree.order.iter().any(|&x| {
                    peak_in_blk[x] >= REMAT_THRESHOLD && bit_is_set(&live_in, x * words, uci)
                });
                if !hits_high {
                    continue;
                }
                let Op::Call(_, ref args) = self.insts[src as usize].op else {
                    continue;
                };
                let Some(&hdl) = args.get(1) else {
                    continue;
                };
                let hdl_ok = match hdl {
                    V::Inst(hi) => {
                        let hb = def_blk.get(hi as usize).copied().unwrap_or(usize::MAX);
                        hb != usize::MAX
                            && other_ubs
                                .iter()
                                .all(|&ub| Self::dominates(&tree.idom, hb, ub))
                    }
                    _ => false,
                };
                if !hdl_ok {
                    continue;
                }
                candidates.push((id, src, lane, other_ubs));
            }
        }
        if candidates.is_empty() {
            return false;
        }
        let mut remat_prefix: Vec<Vec<u32>> = vec![Vec::new(); nb];
        let mut per_blk_repl: FxHashMap<(usize, u32), V> = FxHashMap::default();
        let mut cbuf_clones: FxHashMap<(usize, u32), u32> = FxHashMap::default();
        for (id, src, lane, other_ubs) in candidates {
            let src_template = self.insts[src as usize].clone();
            let ext_ty = self.insts[id as usize].ty;
            for ub in other_ubs {
                let cloned_src = *cbuf_clones.entry((ub, src)).or_insert_with(|| {
                    let cid = self.insts.len() as u32;
                    self.insts.push(src_template.clone());
                    remat_prefix[ub].push(cid);
                    cid
                });
                let clone_ext = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: ext_ty,
                    op: Op::Extract(V::Inst(cloned_src), lane),
                });
                remat_prefix[ub].push(clone_ext);
                per_blk_repl.insert((ub, id), V::Inst(clone_ext));
            }
        }
        self.apply_remat_prefixes(tree, &mut remat_prefix, &per_blk_repl);
        true
    }

    fn sink_cross_block_turing(&mut self, tree: &Tree, loop_depth: &[u32], rounds: usize) -> bool {
        let nb = self.blocks.len();
        let effects = self.effects();
        let reached = |b: usize| b == 0 || tree.idom.get(b).is_some_and(|&d| d != usize::MAX);
        let mut ever_sunk = false;
        for _ in 0..rounds {
            let (cross_idx, words, live_in, _, peak_in_blk, _) = self.compute_liveness_info(tree);
            let ni = self.insts.len();
            let mut lca = vec![usize::MAX; ni];
            let mut pinned = vec![false; ni];
            let mut add_use = |v: V, ub: usize| {
                if let V::Inst(u) = v
                    && (u as usize) < ni
                {
                    let cur = lca[u as usize];
                    lca[u as usize] = if cur == usize::MAX {
                        ub
                    } else {
                        tree.common(cur, ub)
                    };
                }
            };
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, from) in incoming {
                            if from < nb && reached(from) {
                                add_use(v, from);
                            } else if let V::Inst(u) = v
                                && (u as usize) < ni
                            {
                                pinned[u as usize] = true;
                            }
                        }
                    }
                }
                for &id in &self.blocks[b].body {
                    for_each_operand(&self.insts[id as usize].op, |v| add_use(v, b));
                }
                if let Some(Term::CondBr(v, _, _)) = self.blocks[b].term {
                    add_use(v, b);
                }
            }
            let mut sunk_to = vec![usize::MAX; ni];
            let mut prefix: Vec<Vec<u32>> = vec![Vec::new(); nb];
            let mut any_sunk = false;
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    let dst = lca[id as usize];
                    if pinned[id as usize]
                        || dst == usize::MAX
                        || dst == b
                        || !Self::dominates(&tree.idom, b, dst)
                        || !self.is_sinkable_pure(&effects, id)
                    {
                        continue;
                    }
                    let into_deeper_loop = loop_depth[dst] > loop_depth[b];
                    if into_deeper_loop
                        && !((peak_in_blk[dst] >= REMAT_THRESHOLD
                            && self.is_turing_tiny_remat(&effects, id))
                            || self.is_singleton_const_cbuf(id))
                    {
                        continue;
                    }
                    let mut new_live = 0usize;
                    let mut new_non_i1 = false;
                    let mut overflow = false;
                    let mut seen = [u32::MAX; 8];
                    let mut n_seen = 0usize;
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        let V::Inst(u) = v else { return };
                        if !self.is_counted_scalar(u) || seen[..n_seen].contains(&u) {
                            return;
                        }
                        if n_seen < seen.len() {
                            seen[n_seen] = u;
                            n_seen += 1;
                        } else {
                            overflow = true;
                            return;
                        }
                        let already_live = words > 0
                            && (u as usize) < cross_idx.len()
                            && bit_is_set(&live_in, dst * words, cross_idx[u as usize]);
                        if !already_live {
                            new_live += 1;
                            if self.int_bits(self.insts[u as usize].ty) != Some(1) {
                                new_non_i1 = true;
                            }
                        }
                    });
                    if overflow {
                        continue;
                    }
                    let id_is_i1 = self.int_bits(self.insts[id as usize].ty) == Some(1);
                    let max_new = if !self.is_counted_scalar(id)
                        || into_deeper_loop
                        || (id_is_i1 && new_non_i1)
                    {
                        0
                    } else {
                        1
                    };
                    if new_live <= max_new {
                        sunk_to[id as usize] = dst;
                        prefix[dst].push(id);
                        any_sunk = true;
                    }
                }
            }
            if !any_sunk {
                break;
            }
            ever_sunk = true;
            for &b in &tree.order {
                let mut new_body = std::mem::take(&mut prefix[b]);
                for id in self.blocks[b].body.drain(..) {
                    if sunk_to[id as usize] == usize::MAX {
                        new_body.push(id);
                    }
                }
                self.blocks[b].body = new_body;
            }
        }
        ever_sunk
    }

    fn remat_cheap_turing(&mut self, tree: &Tree, loop_depth: &[u32], rounds: usize) -> bool {
        let nb = self.blocks.len();
        let effects = self.effects();
        let mut ever_remat = false;
        for _ in 0..rounds {
            let (cross_idx, words, live_in, _, peak_in_blk, cur_peak) =
                self.compute_liveness_info(tree);
            if cur_peak < REMAT_THRESHOLD || words == 0 {
                break;
            }
            let ni = self.insts.len();
            let (used_in_phi, use_blocks) = collect_use_blocks(self, tree, ni);
            let mut candidates: Vec<(u32, Vec<usize>)> = Vec::new();
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    if used_in_phi[id as usize] || !self.is_counted_scalar(id) {
                        continue;
                    }
                    let uci = cross_idx[id as usize];
                    if uci == u32::MAX {
                        continue;
                    }
                    let is_tiny = self.is_turing_tiny_remat(&effects, id);
                    if !is_tiny && !self.is_turing_cheap_remat(&effects, id) {
                        continue;
                    }
                    let mut zero_counted_ops = true;
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(op) = v
                            && self.is_counted_scalar(op)
                        {
                            zero_counted_ops = false;
                        }
                    });
                    let max_clones = if is_tiny && zero_counted_ops {
                        MAX_ZERO_OP_TINY_CLONES
                    } else if is_tiny {
                        MAX_TINY_CLONES
                    } else {
                        MAX_CHEAP_CLONES
                    };
                    let other_ubs: Vec<usize> = use_blocks[id as usize]
                        .iter()
                        .copied()
                        .filter(|&ub| ub != b)
                        .collect();
                    if other_ubs.is_empty() || other_ubs.len() > max_clones {
                        continue;
                    }
                    let hits_high = tree.order.iter().any(|&x| {
                        peak_in_blk[x] >= REMAT_THRESHOLD && bit_is_set(&live_in, x * words, uci)
                    });
                    if !hits_high {
                        continue;
                    }
                    let ok = other_ubs.iter().all(|&ub| {
                        if loop_depth[ub] > loop_depth[b]
                            && !(is_tiny && peak_in_blk[ub] >= REMAT_THRESHOLD)
                        {
                            return false;
                        }
                        let mut ops_live = true;
                        for_each_operand(&self.insts[id as usize].op, |v| {
                            if let V::Inst(op) = v
                                && self.is_counted_scalar(op)
                                && !((op as usize) < cross_idx.len()
                                    && bit_is_set(&live_in, ub * words, cross_idx[op as usize]))
                            {
                                ops_live = false;
                            }
                        });
                        ops_live
                    });
                    if ok {
                        candidates.push((id, other_ubs));
                    }
                }
            }
            if candidates.is_empty() {
                break;
            }
            ever_remat = true;
            let mut remat_prefix: Vec<Vec<u32>> = vec![Vec::new(); nb];
            let mut per_blk_repl: FxHashMap<(usize, u32), V> = FxHashMap::default();
            for (id, other_ubs) in candidates {
                let template = self.insts[id as usize].clone();
                for ub in other_ubs {
                    let clone_id = self.insts.len() as u32;
                    self.insts.push(template.clone());
                    remat_prefix[ub].push(clone_id);
                    per_blk_repl.insert((ub, id), V::Inst(clone_id));
                }
            }
            self.apply_remat_prefixes(tree, &mut remat_prefix, &per_blk_repl);
        }
        ever_remat
    }

    fn apply_remat_prefixes(
        &mut self,
        tree: &Tree,
        remat_prefix: &mut [Vec<u32>],
        per_blk_repl: &FxHashMap<(usize, u32), V>,
    ) {
        for &b in &tree.order {
            let mut pref = std::mem::take(&mut remat_prefix[b]);
            if pref.is_empty() {
                continue;
            }
            for &cid in &pref {
                map_operands(&mut self.insts[cid as usize].op, |v| {
                    if let V::Inst(u) = v
                        && let Some(&r) = per_blk_repl.get(&(b, u))
                    {
                        r
                    } else {
                        v
                    }
                });
            }
            for &id in &self.blocks[b].body {
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v
                        && let Some(&r) = per_blk_repl.get(&(b, u))
                    {
                        r
                    } else {
                        v
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), t, f)) = self.blocks[b].term
                && let Some(&r) = per_blk_repl.get(&(b, u))
            {
                self.blocks[b].term = Some(Term::CondBr(r, t, f));
            }
            pref.extend(self.blocks[b].body.drain(..));
            self.blocks[b].body = pref;
        }
    }

    /// Intra-block sink-to-first-use with exact `body[target..]` operand
    /// liveness checks so sinking never extends more operands than the sunk
    /// result it replaces (fixing `opt.rs:1728`'s `body[idx + 1..]` slice).
    fn sink_intra_block_exact(&mut self, tree: &Tree) {
        let (cross_idx, words, _, live_out, _, _) = self.compute_liveness_info(tree);
        let effects = self.effects();
        for &b in &tree.order {
            let len = self.blocks[b].body.len();
            if !(12..=MAX_INTRA_BLOCK_LEN).contains(&len) {
                continue;
            }
            let mut body = std::mem::take(&mut self.blocks[b].body);
            let term_use = match self.blocks[b].term {
                Some(Term::CondBr(V::Inst(u), _, _)) => Some(u),
                _ => None,
            };
            let mut idx = body.len();
            while idx > 0 {
                idx -= 1;
                let id = body[idx];
                if !self.is_sinkable_pure(&effects, id) {
                    continue;
                }
                let mut first_use = None;
                for (pos, &other) in body.iter().enumerate().skip(idx + 1) {
                    let mut uses_id = false;
                    for_each_operand(&self.insts[other as usize].op, |v| {
                        if v == V::Inst(id) {
                            uses_id = true;
                        }
                    });
                    if uses_id {
                        first_use = Some(pos);
                        break;
                    }
                }
                let target = match first_use {
                    Some(pos) => pos,
                    None => {
                        let used_after = term_use == Some(id)
                            || (words > 0
                                && (id as usize) < cross_idx.len()
                                && bit_is_set(&live_out, b * words, cross_idx[id as usize]));
                        if used_after {
                            body.len()
                        } else {
                            continue;
                        }
                    }
                };
                if target <= idx + 1 {
                    continue;
                }
                let mut extended = 0usize;
                let mut extended_non_i1 = false;
                let mut overflow = false;
                let mut seen = [u32::MAX; 8];
                let mut n_seen = 0usize;
                for_each_operand(&self.insts[id as usize].op, |v| {
                    let V::Inst(u) = v else { return };
                    if !self.is_counted_scalar(u) || seen[..n_seen].contains(&u) {
                        return;
                    }
                    if n_seen < seen.len() {
                        seen[n_seen] = u;
                        n_seen += 1;
                    } else {
                        overflow = true;
                        return;
                    }
                    let live_at_target = term_use == Some(u)
                        || (words > 0
                            && (u as usize) < cross_idx.len()
                            && bit_is_set(&live_out, b * words, cross_idx[u as usize]))
                        || body[target..].iter().any(|&other| {
                            let mut found = false;
                            for_each_operand(&self.insts[other as usize].op, |ov| {
                                if ov == V::Inst(u) {
                                    found = true;
                                }
                            });
                            found
                        });
                    if !live_at_target {
                        extended += 1;
                        if self.int_bits(self.insts[u as usize].ty) != Some(1) {
                            extended_non_i1 = true;
                        }
                    }
                });
                if overflow {
                    continue;
                }
                let id_is_i1 = self.int_bits(self.insts[id as usize].ty) == Some(1);
                let max_extended = if !self.is_counted_scalar(id) || (id_is_i1 && extended_non_i1) {
                    0
                } else {
                    1
                };
                if extended <= max_extended {
                    let moved = body.remove(idx);
                    body.insert(target - 1, moved);
                }
            }
            self.blocks[b].body = body;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Attr, pred};

    #[test]
    fn parse_opt_in_accepts_only_explicit_truthy_values() {
        for on in ["1", " 1 ", "on", "ON", "true", "True"] {
            assert!(parse_opt_in(on), "expected {on:?} to enable");
        }
        for off in ["", "0", "off", "false", "no", "2", "yes"] {
            assert!(!parse_opt_in(off), "expected {off:?} to stay off");
        }
    }

    #[test]
    fn turing_auto_enables_full_sink_remat_on_compute_stages() {
        let mut m = Module::default();
        let entry = m.new_block();
        let i32t = m.int(32);
        let ptr = m.global("g", i32t, 3);
        let one = m.i32(1);
        let mut vals = Vec::new();
        for _ in 0..70 {
            vals.push(m.load(entry, ptr));
        }
        let mut acc = vals[0];
        for &v in &vals[1..] {
            acc = m.bin(entry, Bin::Add, acc, v);
        }
        let out = m.bin(entry, Bin::Add, acc, one);
        m.store(entry, ptr, out);
        m.terminate(entry, Term::Ret);
        let cfg = m.turing_auto_opt_config(DEAD);
        assert_eq!(cfg.sink_remat, SinkRematMode::CrossBlockRematAndIntraBlock);
    }

    #[test]
    fn fold_trivial_phis_collapses_identical_incoming_edges() {
        let mut m = Module::default();
        let (entry, left, right, join) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let i32t = m.int(32);
        let ptr = m.global("g", i32t, 3);
        let x = m.load(entry, ptr);
        let zero = m.i32(0);
        let cond = m.cmp(entry, pred::NE, x, zero);
        m.terminate(entry, Term::CondBr(cond, left, right));
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        let p = m.phi(join, i32t);
        m.set_phi(p, vec![(x, left), (x, right)]);
        m.store(join, ptr, p);
        m.terminate(join, Term::Ret);
        let tree = m.dominator_tree();
        assert!(m.fold_trivial_phis(&tree));
        assert!(m.blocks[join].phis.is_empty());
    }

    #[test]
    fn remat_const_cbuf_extracts_clones_load_and_extract_together() {
        let mut m = Module::default();
        let (entry, mid, use_a, use_b) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let i32t = m.int(32);
        let i8t = m.int(8);
        let hdl_ty = m.named_struct("dx.types.Handle", vec![]);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ret_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t, i32t, i32t, i32t]);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k13 = m.i32(13);
        let k2_8 = m.i8(2);
        let no = m.bool(false);
        let bind = m.aggregate(bind_ty, &[k0, k0, k0, k2_8]);
        let raw_hdl = m.emit_dx_op(
            entry,
            "createHandleFromBinding",
            Attr::ReadNone,
            hdl_ty,
            217,
            &[bind, k0, no],
        );
        let props = m.aggregate(props_ty, &[k13, k0]);
        let hdl = m.emit_dx_op(
            entry,
            "annotateHandle",
            Attr::ReadNone,
            hdl_ty,
            216,
            &[raw_hdl, props],
        );
        let cb = m.emit_dx_op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            ret_ty,
            59,
            &[hdl, k1],
        );
        let c0 = m.extract(entry, cb, 0);
        let c1 = m.extract(entry, cb, 1);
        let ptr = m.global("g", i32t, 3);
        let mut live = Vec::new();
        for _ in 0..68 {
            live.push(m.load(entry, ptr));
        }
        let cond = m.cmp(entry, pred::NE, live[0], k0);
        m.terminate(entry, Term::Br(mid));
        m.terminate(mid, Term::CondBr(cond, use_a, use_b));
        let mut acc_a = c0;
        let mut acc_b = c0;
        for &v in &live {
            acc_a = m.bin(use_a, Bin::Add, acc_a, v);
            acc_b = m.bin(use_b, Bin::Add, acc_b, v);
        }
        acc_a = m.bin(use_a, Bin::Add, acc_a, c1);
        m.store(use_a, ptr, acc_a);
        m.terminate(use_a, Term::Ret);
        m.store(use_b, ptr, acc_b);
        m.terminate(use_b, Term::Ret);

        let before = m.peak_live_scalars();
        let tree = m.dominator_tree();
        assert!(m.remat_const_cbuf_extracts(&tree));
        let effects = m.effects();
        let _ = m.drop_dead_insts(&effects);
        let after = m.peak_live_scalars();
        assert!(after < before, "expected peak {after} < {before}");
        let cbufs_in_a = m.blocks[use_a]
            .body
            .iter()
            .filter(|&&id| {
                m.call_args(V::Inst(id), "dx.op.cbufferLoadLegacy.i32")
                    .is_some()
            })
            .count();
        assert_eq!(cbufs_in_a, 1, "c0 and c1 must share one cloned cbuf load");
    }

    #[test]
    fn sink_intra_block_exact_does_not_extend_operands_dying_before_target() {
        let mut m = Module::default();
        let b = m.new_block();
        let i32t = m.int(32);
        let ptr = m.global("g", i32t, 3);
        let a = m.load(b, ptr);
        let c = m.load(b, ptr);
        let prod = m.bin(b, Bin::Mul, a, c);
        // Both `a` and `c` have their last use before `prod` is first used.
        let mut acc = m.bin(b, Bin::Add, a, c);
        for _ in 0..10 {
            let t = m.load(b, ptr);
            acc = m.bin(b, Bin::Xor, acc, t);
        }
        let final_v = m.bin(b, Bin::Add, acc, prod);
        m.store(b, ptr, final_v);
        m.terminate(b, Term::Ret);

        let V::Inst(prod_id) = prod else {
            unreachable!()
        };
        let pos_before = m.blocks[b]
            .body
            .iter()
            .position(|&id| id == prod_id)
            .expect("prod present");
        let tree = m.dominator_tree();
        m.sink_intra_block_exact(&tree);
        let pos_after = m.blocks[b]
            .body
            .iter()
            .position(|&id| id == prod_id)
            .expect("prod present");
        assert_eq!(
            pos_after, pos_before,
            "sinking prod past the last use of both a and c would increase peak live count"
        );
    }
}
