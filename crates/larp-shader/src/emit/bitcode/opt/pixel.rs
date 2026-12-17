//! Opt-in pixel-shader-specific DXIL optimizations (`LARP_PIXEL_OPT`).
//!
//! Disabled by default so output stays bit-identical unless enabled. Accepts
//! `1`/`on`/`true`/`all` to enable all five passes, or a comma-separated list
//! of `earlyz`, `bary`, `dedup`, `deriv`, `waveskip` (prefix with `-` or `!`
//! to disable a specific pass, e.g. `all,-waveskip`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use super::{
    Attr, Bin, Cast, Module, Op, Term, TypeDef, V, WaveUniform, for_each_operand, successors,
};
use crate::emit::container::SigElement;

/// Maximum block count for the post-dominator whole-quad CFG analysis.
/// Larger shaders fall back to `Module::whole_quad` from the lowerer.
const MAX_QUAD_CFG_BLOCKS: usize = 4096;

/// Maximum recursion depth when checking whether a branch condition is
/// uniform across every lane of a 2x2 pixel quad.
const MAX_QUAD_UNI_DEPTH: u8 = 16;

/// Enabled subset of `LARP_PIXEL_OPT` sub-passes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PixelOpt {
    /// Ignore the loop-watchdog `abort_block` discard when recovering `EARLY_DEPTH`.
    pub early_depth: bool,
    /// Strip unreferenced `SV_Barycentrics` (`kind == 28`) inputs and clear `BARYCENTRICS`.
    pub strip_bary: bool,
    /// Remove `discard(false)` and duplicate dominated `discard(cond)` calls.
    pub dedup_discards: bool,
    /// Fold `(1, 0)`/`(2, 0)` `quadReadLaneAt.i32` float diffs in quad-uniform blocks
    /// directly into `DerivCoarseX`/`DerivCoarseY` (83/84).
    pub coarse_derivs: bool,
    /// Allow helper-lane-independent dynamic `waveAnyTrue` fast-skip gates in pixel stage.
    pub wave_skip: bool,
}

impl PixelOpt {
    const ALL: Self = Self {
        early_depth: true,
        strip_bary: true,
        dedup_discards: true,
        coarse_derivs: true,
        wave_skip: true,
    };
}

fn parse_pixel_opt(raw: &str) -> PixelOpt {
    let mut opts = PixelOpt::default();
    for part in raw.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        let (enable, name) = if let Some(rest) = token.strip_prefix(['-', '!']) {
            (false, rest.trim())
        } else {
            (true, token)
        };
        if name.eq_ignore_ascii_case("1")
            || name.eq_ignore_ascii_case("on")
            || name.eq_ignore_ascii_case("true")
            || name.eq_ignore_ascii_case("all")
        {
            opts = if enable {
                PixelOpt::ALL
            } else {
                PixelOpt::default()
            };
        } else if name.eq_ignore_ascii_case("0")
            || name.eq_ignore_ascii_case("off")
            || name.eq_ignore_ascii_case("false")
            || name.eq_ignore_ascii_case("none")
        {
            opts = PixelOpt::default();
        } else if name.eq_ignore_ascii_case("earlyz")
            || name.eq_ignore_ascii_case("early_z")
            || name.eq_ignore_ascii_case("early-z")
        {
            opts.early_depth = enable;
        } else if name.eq_ignore_ascii_case("bary")
            || name.eq_ignore_ascii_case("barycentrics")
            || name.eq_ignore_ascii_case("strip_bary")
            || name.eq_ignore_ascii_case("strip-bary")
        {
            opts.strip_bary = enable;
        } else if name.eq_ignore_ascii_case("dedup")
            || name.eq_ignore_ascii_case("discard")
            || name.eq_ignore_ascii_case("dedup_discard")
            || name.eq_ignore_ascii_case("dedup-discard")
        {
            opts.dedup_discards = enable;
        } else if name.eq_ignore_ascii_case("deriv")
            || name.eq_ignore_ascii_case("derivs")
            || name.eq_ignore_ascii_case("coarse_deriv")
            || name.eq_ignore_ascii_case("coarse-deriv")
        {
            opts.coarse_derivs = enable;
        } else if name.eq_ignore_ascii_case("waveskip")
            || name.eq_ignore_ascii_case("wave_skip")
            || name.eq_ignore_ascii_case("wave-skip")
        {
            opts.wave_skip = enable;
        }
    }
    opts
}

fn pixel_opt() -> PixelOpt {
    static OPTS: OnceLock<PixelOpt> = OnceLock::new();
    *OPTS.get_or_init(|| {
        std::env::var("LARP_PIXEL_OPT")
            .ok()
            .map_or_else(PixelOpt::default, |v| parse_pixel_opt(&v))
    })
}

pub(crate) fn pixel_early_depth() -> bool {
    pixel_opt().early_depth
}

pub(crate) fn pixel_strip_bary() -> bool {
    pixel_opt().strip_bary
}

pub(super) fn dedup_discards_enabled() -> bool {
    pixel_opt().dedup_discards
}

pub(super) fn coarse_derivs_enabled() -> bool {
    pixel_opt().coarse_derivs
}

pub(super) fn wave_skip_enabled() -> bool {
    pixel_opt().wave_skip
}

fn is_input_sig_op(name: &str) -> bool {
    let Some(short) = name.strip_prefix("dx.op.") else {
        return false;
    };
    short.starts_with("loadInput.")
        || short.starts_with("evalSnapped.")
        || short.starts_with("evalSampleIndex.")
        || short.starts_with("evalCentroid.")
        || short.starts_with("attributeAtVertex.")
}

fn is_assoc_comm_int_bin(op: Bin) -> bool {
    matches!(op, Bin::Or | Bin::And | Bin::Xor | Bin::Add)
}

impl Module {
    /// Removes unreferenced unpacked `SV_Barycentrics` (`kind == 28`, `row: None`)
    /// entries from `inputs` and remaps `inputSigId` operands of input-reading
    /// intrinsics. Returns `true` when at least one entry was stripped and no
    /// `SV_Barycentrics` input or `dx.op.attributeAtVertex.*` call remains,
    /// so the caller may safely clear `flags::BARYCENTRICS`.
    pub(crate) fn strip_dead_barycentrics(&mut self, inputs: &mut Vec<SigElement>) -> bool {
        if !inputs.iter().any(|e| e.kind == 28 && e.row.is_none()) {
            return false;
        }
        let mut used = vec![false; inputs.len()];
        let mut sites: Vec<(u32, usize)> = Vec::new();
        let mut has_attr_at_vertex = false;
        for blk in &self.blocks {
            for &id in &blk.body {
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                let name = self.funcs[*f as usize].name.as_str();
                if !is_input_sig_op(name) {
                    continue;
                }
                if name.starts_with("dx.op.attributeAtVertex.") {
                    has_attr_at_vertex = true;
                }
                let Some(sig_id) = args
                    .get(1)
                    .and_then(|&v| self.int_value(v))
                    .and_then(|v| usize::try_from(v).ok())
                    .filter(|&v| v < inputs.len())
                else {
                    // Non-constant or out-of-range inputSigId: leave signature intact.
                    return false;
                };
                used[sig_id] = true;
                sites.push((id, sig_id));
            }
        }
        if !inputs
            .iter()
            .enumerate()
            .any(|(idx, e)| e.kind == 28 && e.row.is_none() && !used[idx])
        {
            return false;
        }
        let mut remap = vec![0u32; inputs.len()];
        let mut kept = Vec::with_capacity(inputs.len());
        let mut next_bary_index = 0u32;
        for (old_id, mut el) in inputs.drain(..).enumerate() {
            if el.kind == 28 && el.row.is_none() && !used[old_id] {
                continue;
            }
            if el.kind == 28 {
                el.index = next_bary_index;
                next_bary_index += 1;
            }
            remap[old_id] = kept.len() as u32;
            kept.push(el);
        }
        *inputs = kept;
        for (inst_id, old_id) in sites {
            let new_id = remap[old_id];
            if new_id != old_id as u32 {
                let new_v = self.i32(new_id);
                if let Op::Call(_, ref mut args) = self.insts[inst_id as usize].op
                    && args.len() > 1
                {
                    args[1] = new_v;
                }
            }
        }
        next_bary_index == 0 && !has_attr_at_vertex
    }

    /// Drops `dx.op.discard(false)` and any `dx.op.discard(cond)` dominated by
    /// an earlier `dx.op.discard(cond)` or `dx.op.discard(true)`.
    ///
    /// In D3D12 pixel shaders `discard` is monotone and idempotent (demoting a
    /// lane to a helper for the remainder of execution).
    pub(super) fn dedup_dominated_discards(&mut self) {
        if self.blocks.is_empty() || !self.funcs.iter().any(|f| f.name == "dx.op.discard") {
            return;
        }
        let tree = self.dominator_tree();
        enum Step {
            Enter(usize),
            Leave(usize, bool),
        }
        let mut stack = vec![Step::Enter(0)];
        let mut seen: Vec<V> = Vec::new();
        let mut killed_all = false;
        while let Some(step) = stack.pop() {
            match step {
                Step::Leave(saved_len, saved_killed) => {
                    seen.truncate(saved_len);
                    killed_all = saved_killed;
                }
                Step::Enter(b) => {
                    let saved_len = seen.len();
                    let saved_killed = killed_all;
                    let body = std::mem::take(&mut self.blocks[b].body);
                    let mut kept = Vec::with_capacity(body.len());
                    for id in body {
                        let cond = match &self.insts[id as usize].op {
                            Op::Call(f, args)
                                if self.funcs[*f as usize].name == "dx.op.discard"
                                    && args.len() >= 2 =>
                            {
                                Some(args[1])
                            }
                            _ => None,
                        };
                        let Some(cond) = cond else {
                            kept.push(id);
                            continue;
                        };
                        if killed_all || self.int_k(cond) == Some((1, 0)) || seen.contains(&cond) {
                            continue;
                        }
                        if self.int_k(cond) == Some((1, 1)) {
                            killed_all = true;
                        } else {
                            seen.push(cond);
                        }
                        kept.push(id);
                    }
                    self.blocks[b].body = kept;
                    stack.push(Step::Leave(saved_len, saved_killed));
                    for &child in tree.children[b].iter().rev() {
                        stack.push(Step::Enter(child));
                    }
                }
            }
        }
    }

    /// Folds same-block `bitcast(quadReadLaneAt.i32(x, a)) - bitcast(quadReadLaneAt.i32(x, b))`
    /// in quad-converged blocks (`whole_quad` union `uniform_quad_blocks`).
    ///
    /// Pairs `(1, 0)` and `(2, 0)` emit `DerivCoarseX` (83) / `DerivCoarseY` (84)
    /// directly without a trailing `quadReadLaneAt.f32` broadcast. Pairs `(3, 2)`
    /// and `(3, 1)` keep `DerivFineX`/`DerivFineY` + `quadReadLaneAt.f32`.
    pub(super) fn fold_pixel_quad_derivatives(&mut self) {
        if self.blocks.is_empty()
            || !self
                .funcs
                .iter()
                .any(|f| f.name == "dx.op.quadReadLaneAt.i32")
        {
            return;
        }
        let non_quad = self.non_quad_uniform_blocks();
        for block in 0..self.blocks.len() {
            if !self.whole_quad.contains(&block) && non_quad[block] {
                continue;
            }
            let mut reads = HashSet::new();
            let mut floats = HashMap::new();
            for i in std::mem::take(&mut self.blocks[block].body) {
                if let Some((x, opcode, lane)) = self.quad_difference(i, &reads) {
                    let (float, i32t) = (self.float(), self.int(32));
                    let input = *floats.entry(x).or_insert_with(|| {
                        if let Some(&Op::Cast(Cast::Bitcast, f)) = self.op_of(x)
                            && self.type_of(f) == float
                        {
                            f
                        } else {
                            self.cast(block, Cast::Bitcast, x, float)
                        }
                    });
                    let unary_ty = self.func_ty(float, vec![i32t, float]);
                    self.ptr(unary_ty);
                    let unary_fn =
                        self.function("dx.op.unary.f32", unary_ty, Some(Attr::ReadNone), false);
                    if lane == 0 && (opcode == 85 || opcode == 86) {
                        let coarse = if opcode == 85 { 83 } else { 84 };
                        let V::Func(f) = unary_fn else { unreachable!() };
                        let code = self.i32(coarse);
                        self.insts[i as usize].op = Op::Call(f, vec![code, input]);
                    } else {
                        let code = self.i32(opcode);
                        let fine = self.call(block, unary_fn, vec![code, input]);
                        let q_ty = self.func_ty(float, vec![i32t, float, i32t]);
                        self.ptr(q_ty);
                        let V::Func(f) = self.function(
                            "dx.op.quadReadLaneAt.f32",
                            q_ty,
                            Some(Attr::NoUnwind),
                            false,
                        ) else {
                            unreachable!()
                        };
                        let code = self.i32(122);
                        let lane = self.i32(lane);
                        self.insts[i as usize].op = Op::Call(f, vec![code, fine, lane]);
                    }
                } else if let Op::Call(f, _) = self.insts[i as usize].op {
                    match self.funcs[f as usize].name.as_str() {
                        "dx.op.quadReadLaneAt.i32" => {
                            reads.insert(V::Inst(i));
                        }
                        "dx.op.discard" => reads.clear(),
                        _ => {}
                    }
                }
                self.blocks[block].body.push(i);
            }
        }
    }

    fn is_quad_op_step(&self, v: V) -> Option<(u32, V, u8)> {
        let V::Inst(id) = v else {
            return None;
        };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        let short = self.funcs[*f as usize].name.strip_prefix("dx.op.")?;
        if !short.starts_with("quadOp.") || args.len() < 3 {
            return None;
        }
        if self.int_value(args[0]) != Some(123) {
            return None;
        }
        let axis = u8::try_from(self.int_value(args[2])?).ok()?;
        (axis <= 1).then_some((id, args[1], axis))
    }

    fn match_quad_axis_reduce(
        &self,
        v: V,
        non_quad: &[bool],
        block_of: &[usize],
    ) -> Option<(Bin, V, u8)> {
        let V::Inst(id) = v else {
            return None;
        };
        let inst = &self.insts[id as usize];
        let Op::Bin(op, a, b) = inst.op else {
            return None;
        };
        if !is_assoc_comm_int_bin(op) || !matches!(self.types[inst.ty.0 as usize], TypeDef::Int(_))
        {
            return None;
        }
        let b_inst = block_of[id as usize];
        if b_inst >= non_quad.len() || non_quad[b_inst] {
            return None;
        }
        for (q_side, plain) in [(b, a), (a, b)] {
            if let Some((qid, src, axis)) = self.is_quad_op_step(q_side)
                && src == plain
                && block_of[qid as usize] == b_inst
            {
                return Some((op, src, axis));
            }
        }
        None
    }

    fn is_quad_uniform_value(
        &self,
        v: V,
        read_block: usize,
        facts: &WaveUniform,
        non_quad: &[bool],
        depth: u8,
    ) -> bool {
        if facts.at(v, read_block) {
            return true;
        }
        let V::Inst(id) = v else {
            return false;
        };
        let Some(next_depth) = depth.checked_sub(1) else {
            return false;
        };
        let def_b = facts.block_of[id as usize];
        if def_b < non_quad.len()
            && !non_quad[def_b]
            && let Some((op1, mid, axis1)) =
                self.match_quad_axis_reduce(v, non_quad, &facts.block_of)
            && let Some((op0, _, axis0)) =
                self.match_quad_axis_reduce(mid, non_quad, &facts.block_of)
            && op0 == op1
            && axis0 != axis1
            && let V::Inst(mid_id) = mid
            && facts.block_of[mid_id as usize] == def_b
        {
            return true;
        }
        match &self.insts[id as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                self.is_quad_uniform_value(*a, read_block, facts, non_quad, next_depth)
                    && self.is_quad_uniform_value(*b, read_block, facts, non_quad, next_depth)
            }
            Op::Cast(_, a) | Op::Extract(a, _) => {
                self.is_quad_uniform_value(*a, read_block, facts, non_quad, next_depth)
            }
            Op::Select(c, t, f) => {
                self.is_quad_uniform_value(*c, read_block, facts, non_quad, next_depth)
                    && self.is_quad_uniform_value(*t, read_block, facts, non_quad, next_depth)
                    && self.is_quad_uniform_value(*f, read_block, facts, non_quad, next_depth)
            }
            Op::Call(f, args) if def_b < non_quad.len() && !non_quad[def_b] => {
                let name = self.funcs[*f as usize].name.as_str();
                name.strip_prefix("dx.op.")
                    .is_some_and(|s| s.starts_with("quadReadLaneAt."))
                    && args.len() >= 3
                    && self.int_value(args[0]) == Some(122)
                    && self
                        .int_value(args[2])
                        .is_some_and(|lane| (0..=3).contains(&lane))
            }
            _ => false,
        }
    }

    fn non_quad_uniform_blocks(&self) -> Vec<bool> {
        let nb = self.blocks.len();
        if nb == 0 || nb > MAX_QUAD_CFG_BLOCKS {
            return vec![true; nb];
        }
        let reached = self.reached();
        let facts = self.wave_uniformity();
        let exit = nb;
        let words = (nb + 1).div_ceil(64);
        let bit_get = |bits: &[u64], idx: usize| (bits[idx / 64] >> (idx % 64)) & 1 != 0;
        let bit_set = |bits: &mut [u64], idx: usize| bits[idx / 64] |= 1u64 << (idx % 64);

        let mut rpreds: Vec<Vec<usize>> = vec![Vec::new(); nb + 1];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            let succs = successors(blk.term);
            if succs.is_empty() {
                rpreds[exit].push(b);
            } else {
                for &s in succs.iter() {
                    if s < nb && reached[s] {
                        rpreds[s].push(b);
                    }
                }
            }
        }
        let mut exit_reach = vec![false; nb + 1];
        let mut stack = vec![exit];
        exit_reach[exit] = true;
        while let Some(cur) = stack.pop() {
            for &p in &rpreds[cur] {
                if !exit_reach[p] {
                    exit_reach[p] = true;
                    stack.push(p);
                }
            }
        }

        let mut pdom = vec![vec![!0u64; words]; nb + 1];
        pdom[exit].fill(0);
        bit_set(&mut pdom[exit], exit);
        let mut tmp = vec![0u64; words];
        loop {
            let mut changed = false;
            for b in (0..nb).rev() {
                if !exit_reach[b] {
                    continue;
                }
                let succs = successors(self.blocks[b].term);
                let mut first = true;
                if succs.is_empty() {
                    tmp.copy_from_slice(&pdom[exit]);
                    first = false;
                } else {
                    for &s in succs.iter() {
                        if s < nb && exit_reach[s] {
                            if first {
                                tmp.copy_from_slice(&pdom[s]);
                                first = false;
                            } else {
                                for k in 0..words {
                                    tmp[k] &= pdom[s][k];
                                }
                            }
                        }
                    }
                }
                if first {
                    continue;
                }
                bit_set(&mut tmp, b);
                if tmp != pdom[b] {
                    pdom[b].copy_from_slice(&tmp);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut non_quad: Vec<bool> = reached.iter().map(|&r| !r).collect();
        let mut visited = vec![false; nb];
        let mut queue = Vec::new();
        loop {
            let mut changed = false;
            for b in 0..nb {
                if !reached[b] {
                    continue;
                }
                let Some(Term::CondBr(cond, t, f)) = self.blocks[b].term else {
                    continue;
                };
                if t == f
                    || self.is_quad_uniform_value(cond, b, &facts, &non_quad, MAX_QUAD_UNI_DEPTH)
                {
                    continue;
                }
                visited.fill(false);
                queue.clear();
                for s in [t, f] {
                    if s < nb
                        && reached[s]
                        && !visited[s]
                        && !(exit_reach[b] && s != b && bit_get(&pdom[b], s))
                    {
                        visited[s] = true;
                        queue.push(s);
                    }
                }
                let mut head = 0;
                while head < queue.len() {
                    let x = queue[head];
                    head += 1;
                    if !non_quad[x] {
                        non_quad[x] = true;
                        changed = true;
                    }
                    for &s in successors(self.blocks[x].term).iter() {
                        if s < nb
                            && reached[s]
                            && !visited[s]
                            && !(exit_reach[b] && s != b && bit_get(&pdom[b], s))
                        {
                            visited[s] = true;
                            queue.push(s);
                        }
                    }
                }
                for &loop_id in &facts.loops_of[b] {
                    for (x, &in_loop) in facts.loops[loop_id as usize].iter().enumerate() {
                        if in_loop && !non_quad[x] {
                            non_quad[x] = true;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        non_quad
    }

    fn is_helper_reading_inst(&self, id: u32) -> bool {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return false;
        };
        let Some(short) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
            return false;
        };
        short.starts_with("quad")
            || short.starts_with("sample.")
            || short.starts_with("sampleBias.")
            || short.starts_with("sampleCmp.")
            || short == "calculateLOD"
            || short.starts_with("calculateLOD.")
            || (short.starts_with("unary.")
                && args
                    .first()
                    .and_then(|&code| self.int_value(code))
                    .is_some_and(|code| matches!(code, 83..=86)))
    }

    /// Marks every instruction whose value on a pixel helper lane can be
    /// observed by a quad op, screen-space derivative, implicit-LOD sample, or
    /// any `CondBr` condition able to reach such a block (plus `Load` -> `Store`).
    pub(super) fn pixel_helper_dependent(&self) -> Vec<bool> {
        let nb = self.blocks.len();
        let reached = self.reached();
        let mut reaches_qd = vec![false; nb];
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
        let mut seeds: Vec<V> = Vec::new();
        let mut work: Vec<usize> = Vec::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &s in successors(blk.term).iter() {
                if s < nb && reached[s] {
                    preds[s].push(b);
                }
            }
            for &id in &blk.body {
                if self.is_helper_reading_inst(id) {
                    if !reaches_qd[b] {
                        reaches_qd[b] = true;
                        work.push(b);
                    }
                    for_each_operand(&self.insts[id as usize].op, |v| seeds.push(v));
                }
            }
        }
        while let Some(cur) = work.pop() {
            for &p in &preds[cur] {
                if !reaches_qd[p] {
                    reaches_qd[p] = true;
                    work.push(p);
                }
            }
        }
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            if let Some(Term::CondBr(cond, t, f)) = blk.term
                && ((t < nb && reaches_qd[t]) || (f < nb && reaches_qd[f]))
            {
                seeds.push(cond);
            }
        }
        let mut cone = vec![false; self.insts.len()];
        self.backward_cone(&seeds, &mut cone);
        cone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::pred;
    use crate::emit::shader::Shader;

    #[test]
    fn parse_pixel_opt_defaults_and_tokens() {
        assert_eq!(parse_pixel_opt(""), PixelOpt::default());
        assert_eq!(parse_pixel_opt("0"), PixelOpt::default());
        assert_eq!(parse_pixel_opt("off"), PixelOpt::default());
        assert_eq!(parse_pixel_opt("1"), PixelOpt::ALL);
        assert_eq!(parse_pixel_opt("all"), PixelOpt::ALL);
        let sub = parse_pixel_opt("all,-waveskip,!early-z");
        assert!(!sub.wave_skip);
        assert!(!sub.early_depth);
        assert!(sub.strip_bary && sub.dedup_discards && sub.coarse_derivs);
        let only = parse_pixel_opt("bary, deriv");
        assert!(only.strip_bary && only.coarse_derivs);
        assert!(!only.early_depth && !only.dedup_discards && !only.wave_skip);
    }

    #[test]
    fn strip_dead_barycentrics_remaps_and_preserves_live() {
        let mut s = Shader::new(true);
        let b = s.entry;
        s.inputs.push(SigElement {
            name: "SV_Barycentrics".into(),
            index: 0,
            kind: 28,
            comp: 9,
            interp: 2,
            row: None,
            col: 0,
            cols: 3,
            usage: 0b011,
            half: false,
        });
        s.inputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 0,
            kind: 0,
            comp: 9,
            interp: 2,
            row: Some(0),
            col: 0,
            cols: 2,
            usage: 0b01,
            half: false,
        });
        let sig1 = s.m.i32(1);
        let z = s.m.i32(0);
        let c0 = s.m.i8(0);
        let u = s.m.undef(s.t.i32);
        let ld = s.op(
            b,
            "loadInput.f32",
            Attr::ReadNone,
            s.t.f32,
            4,
            &[sig1, z, c0, u],
        );
        let ptr = s.m.global("o", s.t.f32, 3);
        s.m.store(b, ptr, ld);
        s.m.terminate(b, Term::Ret);

        assert!(s.m.strip_dead_barycentrics(&mut s.inputs));
        assert_eq!(s.inputs.len(), 1);
        assert_eq!(s.inputs[0].name, "TEXCOORD");
        let V::Inst(ld_id) = ld else { panic!() };
        let Op::Call(_, ref args) = s.m.insts[ld_id as usize].op else {
            panic!()
        };
        assert_eq!(s.m.int_value(args[1]), Some(0));

        // Live SV_Barycentrics must be preserved and return false.
        let mut s2 = Shader::new(true);
        let b2 = s2.entry;
        s2.inputs.push(SigElement {
            name: "SV_Barycentrics".into(),
            index: 0,
            kind: 28,
            comp: 9,
            interp: 2,
            row: None,
            col: 0,
            cols: 3,
            usage: 0b001,
            half: false,
        });
        let z2 = s2.m.i32(0);
        let c2 = s2.m.i8(0);
        let u2 = s2.m.undef(s2.t.i32);
        let ld2 = s2.op(
            b2,
            "loadInput.f32",
            Attr::ReadNone,
            s2.t.f32,
            4,
            &[z2, z2, c2, u2],
        );
        let ptr2 = s2.m.global("o2", s2.t.f32, 3);
        s2.m.store(b2, ptr2, ld2);
        s2.m.terminate(b2, Term::Ret);
        assert!(!s2.m.strip_dead_barycentrics(&mut s2.inputs));
        assert_eq!(s2.inputs.len(), 1);

        // Dead SV_Barycentrics alongside live attributeAtVertex strips and remaps,
        // but returns false because attributeAtVertex still requires BARYCENTRICS.
        let mut s3 = Shader::new(true);
        let b3 = s3.entry;
        s3.inputs.push(SigElement {
            name: "SV_Barycentrics".into(),
            index: 0,
            kind: 28,
            comp: 9,
            interp: 2,
            row: None,
            col: 0,
            cols: 3,
            usage: 0b001,
            half: false,
        });
        s3.inputs.push(SigElement {
            name: "TEXCOORD".into(),
            index: 0,
            kind: 0,
            comp: 9,
            interp: 1,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 0b001,
            half: false,
        });
        let sig1_3 = s3.m.i32(1);
        let z3 = s3.m.i32(0);
        let c3 = s3.m.i8(0);
        let v3 = s3.m.i8(1);
        let aav = s3.op(
            b3,
            "attributeAtVertex.f32",
            Attr::ReadNone,
            s3.t.f32,
            137,
            &[sig1_3, z3, c3, v3],
        );
        let ptr3 = s3.m.global("o3", s3.t.f32, 3);
        s3.m.store(b3, ptr3, aav);
        s3.m.terminate(b3, Term::Ret);
        assert!(!s3.m.strip_dead_barycentrics(&mut s3.inputs));
        assert_eq!(s3.inputs.len(), 1);
        assert_eq!(s3.inputs[0].name, "TEXCOORD");
        let V::Inst(aav_id) = aav else { panic!() };
        let Op::Call(_, ref aav_args) = s3.m.insts[aav_id as usize].op else {
            panic!()
        };
        assert_eq!(s3.m.int_value(aav_args[1]), Some(0));
    }

    #[test]
    fn dedup_discards_removes_false_and_dominated_duplicates() {
        let mut s = Shader::new(true);
        let b0 = s.entry;
        let b1 = s.m.new_block();
        let b2 = s.m.new_block();
        let lane = s.op(b0, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero = s.m.i32(0);
        let cond = s.m.cmp(b0, pred::EQ, lane, zero);
        let cond2 = s.m.cmp(b0, pred::NE, lane, zero);
        let f_const = s.m.bool(false);
        let voidt = s.t.void;
        s.op(b0, "discard", Attr::NoUnwind, voidt, 82, &[f_const]);
        s.op(b0, "discard", Attr::NoUnwind, voidt, 82, &[cond]);
        s.op(b0, "discard", Attr::NoUnwind, voidt, 82, &[cond]);
        s.m.terminate(b0, Term::CondBr(cond2, b1, b2));
        s.op(b1, "discard", Attr::NoUnwind, voidt, 82, &[cond]);
        s.op(b1, "discard", Attr::NoUnwind, voidt, 82, &[cond2]);
        s.m.terminate(b1, Term::Ret);
        s.op(b2, "discard", Attr::NoUnwind, voidt, 82, &[cond2]);
        s.m.terminate(b2, Term::Ret);

        s.m.dedup_dominated_discards();
        let count_disc = |m: &Module, blk: usize| {
            m.blocks[blk]
                .body
                .iter()
                .filter(|&&id| {
                    matches!(&m.insts[id as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.discard")
                })
                .count()
        };
        assert_eq!(count_disc(&s.m, b0), 1);
        assert_eq!(count_disc(&s.m, b1), 1);
        assert_eq!(count_disc(&s.m, b2), 1);
    }

    #[test]
    fn loop_abort_discard_only_recovers_early_depth_when_opted_in() {
        let mut s = Shader::new(true);
        let b = s.entry;
        let t = s.m.bool(true);
        let voidt = s.t.void;
        let abort_d = s.op(b, "discard", Attr::NoUnwind, voidt, 82, &[t]);
        s.m.note_loop_abort_discard(abort_d);
        s.m.terminate(b, Term::Ret);

        let used = s.m.usage();
        assert!(used.discard);
        assert!(!used.non_abort_discard);
        assert!(!s.can_recover_early_depth_with(&used, false));
        assert!(s.can_recover_early_depth_with(&used, true));

        // Adding a real discard blocks recovery even when opted in.
        let mut s2 = Shader::new(true);
        let b2 = s2.entry;
        let t2 = s2.m.bool(true);
        let v2 = s2.t.void;
        let abort2 = s2.op(b2, "discard", Attr::NoUnwind, v2, 82, &[t2]);
        s2.m.note_loop_abort_discard(abort2);
        s2.op(b2, "discard", Attr::NoUnwind, v2, 82, &[t2]);
        s2.m.terminate(b2, Term::Ret);
        let used2 = s2.m.usage();
        assert!(used2.non_abort_discard);
        assert!(!s2.can_recover_early_depth_with(&used2, true));
    }

    #[test]
    fn fold_pixel_quad_derivatives_emits_coarse_and_respects_divergence() {
        let mut s = Shader::new(true);
        let b0 = s.entry;
        let b_div = s.m.new_block();
        let b_exit = s.m.new_block();
        let ptr = s.m.global("g", s.t.f32, 3);
        let f = s.m.load(b0, ptr);
        let x = s.m.cast(b0, Cast::Bitcast, f, s.t.i32);
        let l0 = s.m.i32(0);
        let l1 = s.m.i32(1);
        let l2 = s.m.i32(2);
        let q0 = s.op(
            b0,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l0],
        );
        let q1 = s.op(
            b0,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l1],
        );
        let q2 = s.op(
            b0,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l2],
        );
        let f0 = s.m.cast(b0, Cast::Bitcast, q0, s.t.f32);
        let f1 = s.m.cast(b0, Cast::Bitcast, q1, s.t.f32);
        let f2 = s.m.cast(b0, Cast::Bitcast, q2, s.t.f32);
        let dx = s.m.bin(b0, Bin::Sub, f1, f0);
        let dy = s.m.bin(b0, Bin::Sub, f2, f0);
        s.m.store(b0, ptr, dx);
        s.m.store(b0, ptr, dy);
        // Divergent branch into b_div must not fold to DerivCoarse.
        let lane = s.op(b0, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let cond = s.m.cmp(b0, pred::EQ, lane, l0);
        s.m.terminate(b0, Term::CondBr(cond, b_div, b_exit));
        let dq0 = s.op(
            b_div,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l0],
        );
        let dq1 = s.op(
            b_div,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l1],
        );
        let df0 = s.m.cast(b_div, Cast::Bitcast, dq0, s.t.f32);
        let df1 = s.m.cast(b_div, Cast::Bitcast, dq1, s.t.f32);
        let ddx = s.m.bin(b_div, Bin::Sub, df1, df0);
        s.m.store(b_div, ptr, ddx);
        s.m.terminate(b_div, Term::Br(b_exit));
        s.m.terminate(b_exit, Term::Ret);

        s.m.fold_pixel_quad_derivatives();
        let V::Inst(dx_id) = dx else { panic!() };
        let V::Inst(dy_id) = dy else { panic!() };
        let V::Inst(ddx_id) = ddx else { panic!() };
        assert!(matches!(
            &s.m.insts[dx_id as usize].op,
            Op::Call(fun, args)
                if s.m.funcs[*fun as usize].name == "dx.op.unary.f32"
                    && s.m.int_value(args[0]) == Some(83)
        ));
        assert!(matches!(
            &s.m.insts[dy_id as usize].op,
            Op::Call(fun, args)
                if s.m.funcs[*fun as usize].name == "dx.op.unary.f32"
                    && s.m.int_value(args[0]) == Some(84)
        ));
        assert!(matches!(
            s.m.insts[ddx_id as usize].op,
            Op::Bin(Bin::Sub, ..)
        ));
        assert!(!s.m.blocks[b0].body.iter().any(|&id| {
            matches!(&s.m.insts[id as usize].op, Op::Call(fun, _) if s.m.funcs[*fun as usize].name == "dx.op.quadReadLaneAt.f32")
        }));
    }

    #[test]
    fn pixel_wave_skip_allows_independent_and_blocks_ctrl_dep_on_deriv() {
        let build = |feeds_deriv_branch: bool| -> usize {
            let mut s = Shader::new(true);
            let b0 = s.entry;
            let b1 = s.m.new_block();
            let b2 = s.m.new_block();
            let ptr_x = s.m.global("px", s.t.f32, 3);
            let ptr_o = s.m.global("po", s.t.f32, 3);
            let lane = s.op(b0, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
            let zero_i = s.m.i32(0);
            let cond = s.m.cmp(b0, pred::NE, lane, zero_i);
            let x = s.m.load(b0, ptr_x);
            let one = s.m.f32(1.0f32.to_bits());
            let mut acc = x;
            for _ in 0..24 {
                acc = s.op(
                    b0,
                    "tertiary.f32",
                    Attr::ReadNone,
                    s.t.f32,
                    46,
                    &[acc, x, one],
                );
            }
            let zero_f = s.m.f32(0.0f32.to_bits());
            let sel = s.m.select(b0, cond, acc, zero_f);
            s.m.store(b0, ptr_o, sel);
            let br_cond = s.m.cmp(b0, pred::OGT, sel, zero_f);
            s.m.terminate(b0, Term::CondBr(br_cond, b1, b2));
            if feeds_deriv_branch {
                let d = s.op(b1, "unary.f32", Attr::ReadNone, s.t.f32, 83, &[x]);
                s.m.store(b1, ptr_o, d);
            }
            s.m.terminate(b1, Term::Br(b2));
            s.m.terminate(b2, Term::Ret);
            let before = s.m.blocks.len();
            s.m.guard_material_work_impl(false, true, true, true);
            s.m.blocks.len() - before
        };
        assert_eq!(
            build(false),
            2,
            "independent pixel select should emit waveAnyTrue gate"
        );
        assert_eq!(
            build(true),
            0,
            "select controlling a branch to a derivative must not skip"
        );
    }

    #[test]
    fn fold_pixel_quad_derivatives_follows_quad_live_butterfly_and_keeps_fine_pair() {
        let mut s = Shader::new(true);
        let b0 = s.entry;
        let b_live = s.m.new_block();
        let b_dead = s.m.new_block();
        let helper = s.op(b0, "isHelperLane.i1", Attr::ReadOnly, s.t.i1, 221, &[]);
        let t = s.m.bool(true);
        let own = s.m.bin(b0, Bin::Xor, helper, t);
        let own_i = s.m.cast(b0, Cast::ZExt, own, s.t.i32);
        let ax = s.m.i8(0);
        let ay = s.m.i8(1);
        let rx = s.op(b0, "quadOp.i32", Attr::NoUnwind, s.t.i32, 123, &[own_i, ax]);
        let pair = s.m.bin(b0, Bin::Or, own_i, rx);
        let ry = s.op(b0, "quadOp.i32", Attr::NoUnwind, s.t.i32, 123, &[pair, ay]);
        let any = s.m.bin(b0, Bin::Or, pair, ry);
        let z = s.m.i32(0);
        let any_b = s.m.cmp(b0, pred::NE, any, z);
        s.m.terminate(b0, Term::CondBr(any_b, b_live, b_dead));

        let ptr = s.m.global("gq", s.t.f32, 3);
        let f = s.m.load(b_live, ptr);
        let x = s.m.cast(b_live, Cast::Bitcast, f, s.t.i32);
        let l0 = s.m.i32(0);
        let l1 = s.m.i32(1);
        let l2 = s.m.i32(2);
        let l3 = s.m.i32(3);
        let q0 = s.op(
            b_live,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l0],
        );
        let q1 = s.op(
            b_live,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l1],
        );
        let q2 = s.op(
            b_live,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l2],
        );
        let q3 = s.op(
            b_live,
            "quadReadLaneAt.i32",
            Attr::NoUnwind,
            s.t.i32,
            122,
            &[x, l3],
        );
        let f0 = s.m.cast(b_live, Cast::Bitcast, q0, s.t.f32);
        let f1 = s.m.cast(b_live, Cast::Bitcast, q1, s.t.f32);
        let f2 = s.m.cast(b_live, Cast::Bitcast, q2, s.t.f32);
        let f3 = s.m.cast(b_live, Cast::Bitcast, q3, s.t.f32);
        let dx_c = s.m.bin(b_live, Bin::Sub, f1, f0);
        let dx_f = s.m.bin(b_live, Bin::Sub, f3, f2);
        s.m.store(b_live, ptr, dx_c);
        s.m.store(b_live, ptr, dx_f);
        s.m.terminate(b_live, Term::Ret);
        s.m.terminate(b_dead, Term::Ret);

        s.m.fold_pixel_quad_derivatives();
        let V::Inst(dxc_id) = dx_c else { panic!() };
        let V::Inst(dxf_id) = dx_f else { panic!() };
        assert!(matches!(
            &s.m.insts[dxc_id as usize].op,
            Op::Call(fun, args)
                if s.m.funcs[*fun as usize].name == "dx.op.unary.f32"
                    && s.m.int_value(args[0]) == Some(83)
        ));
        assert!(matches!(
            &s.m.insts[dxf_id as usize].op,
            Op::Call(fun, args)
                if s.m.funcs[*fun as usize].name == "dx.op.quadReadLaneAt.f32"
                    && s.m.int_value(args[2]) == Some(2)
        ));
    }
}
