//! Node splitting: a small join block that computes nothing observable is copied once per
//! predecessor, so that each copy has a single way in. Two joins that cross (a jump past a
//! block that other paths share) then no longer cross.
//! `docs/OPT.md` section 5 states the conditions.

use fd_core::BitSet;
use fd_ir::{Block, Cfg, Function, Inst, InstData, Op};

use crate::undo::UndoLog;

/// Largest block copied: instructions besides its parameters and its terminator.
pub(crate) const MAX_SPLIT_INSTS: usize = 8;
/// Most predecessors of a block that is copied.
const MAX_SPLIT_PREDS: usize = 8;

#[derive(Default)]
pub(crate) struct SplitScratch {
    cfg: Cfg,
    escapes: BitSet<Inst>,
    /// Old instruction of the block being copied → its copy (pairs, in block order).
    map: Vec<(Inst, Inst)>,
    args: Vec<Inst>,
    candidates: Vec<Block>,
}

/// Copies every small side-effect-free join block that jumps to another join once per
/// predecessor beyond the first; returns the number of copies made. `budget` bounds the
/// instructions copied.
pub(crate) fn split_joins(
    func: &mut Function,
    s: &mut SplitScratch,
    log: &mut UndoLog,
    budget: &mut usize,
    focus: Option<&BitSet<Block>>,
) -> u32 {
    find_candidates(func, s, focus);
    let mut copies = 0;
    for i in 0..s.candidates.len() {
        let block = s.candidates[i];
        copies += split_one(func, s, log, block, budget);
    }
    copies
}

/// The blocks [`split_joins`] would copy, into `s.candidates` (and `s.cfg` current).
pub(crate) fn find_candidates(func: &Function, s: &mut SplitScratch, focus: Option<&BitSet<Block>>) {
    s.cfg.compute(func);
    crate::merge::compute_escapes(func, &mut s.escapes);
    s.candidates.clear();
    for &block in s.cfg.rpo() {
        if block == func.entry() || !splittable(func, s, block) {
            continue;
        }
        // With a focus, only blocks that jump to a target of a `goto`.
        let jumps_to = func.terminator(block).and_then(|t| func.succ_edges(t).next()).map(|e| func.edge_target(e));
        if let (Some(focus), Some(target)) = (focus, jumps_to)
            && !focus.contains(target)
        {
            continue;
        }
        s.candidates.push(block);
    }
}

pub(crate) fn candidates(s: &SplitScratch) -> &[Block] {
    &s.candidates
}

/// Copies `block` once per predecessor beyond the first (its predecessors as `s.cfg` has them).
pub(crate) fn split_one(func: &mut Function, s: &mut SplitScratch, log: &mut UndoLog, block: Block, budget: &mut usize) -> u32 {
    let size = func.block_insts(block).count();
    let preds = s.cfg.preds(block).len();
    if preds < 2 || size * (preds - 1) > *budget {
        return 0;
    }
    *budget -= size * (preds - 1);
    // The first predecessor keeps the original.
    for p in 1..preds {
        let edge = s.cfg.pred_edges(block)[p];
        let copy = copy_block(func, s, log, block);
        log.edge(func, edge);
        func.set_edge_target(edge, copy);
    }
    preds as u32 - 1
}

/// A join entered only by forward edges, at most `MAX_SPLIT_PREDS` of them, that ends in a jump
/// to another join and holds only instructions without effects (loads included) whose values
/// are used in the block itself or as its jump's arguments.
fn splittable(func: &Function, s: &SplitScratch, block: Block) -> bool {
    let preds = s.cfg.preds(block);
    if preds.len() < 2 || preds.len() > MAX_SPLIT_PREDS {
        return false;
    }
    let Some(rpo) = s.cfg.rpo_index(block) else { return false };
    if preds.iter().any(|&pred| s.cfg.rpo_index(pred).is_none_or(|p| p >= rpo)) {
        return false;
    }
    let Some(term) = func.terminator(block) else { return false };
    if func.op(term) != Op::Jump {
        return false;
    }
    let Some(edge) = func.succ_edges(term).next() else { return false };
    let target = func.edge_target(edge);
    if target == block || s.cfg.preds(target).len() < 2 {
        return false;
    }
    let mut body = 0;
    for inst in func.block_insts(block) {
        let op = func.op(inst);
        if inst == term {
            continue;
        }
        if op == Op::Param {
            if s.escapes.contains(inst) {
                return false;
            }
            continue;
        }
        body += 1;
        let mode = crate::knobs::knob("FD_SPLIT_EFFECTS").unwrap_or_default();
        let effects_ok = (mode == "1" || (mode == "nocall" && !op.has_site() && op != Op::Intrinsic))
            && !matches!(op, Op::Undef | Op::Shuffle | Op::EntryReg | Op::Param);
        let free = effects_ok
            || op == Op::Load
            || (func.is_removable_when_unused(inst) && !matches!(op, Op::Undef | Op::Shuffle));
        if !free || body > max_split_insts() || s.escapes.contains(inst) {
            return false;
        }
    }
    true
}

/// A copy of `block` (same parameters, instructions and jump), not yet entered.
fn copy_block(func: &mut Function, s: &mut SplitScratch, log: &mut UndoLog, block: Block) -> Block {
    let copy = func.add_block();
    log.block(copy);
    s.map.clear();
    let mut last = None;
    let params: Vec<Inst> = func.block_params(block).collect();
    for param in params {
        let new = func.add_param_after(copy, func.ty(param), last);
        log.param(new);
        last = Some(new);
        s.map.push((param, new));
    }
    let mut cursor = func.first_inst(block);
    while let Some(inst) = cursor {
        cursor = func.next_inst(inst);
        let op = func.op(inst);
        if op == Op::Param {
            continue;
        }
        let va = func.inst_va(inst);
        let new = if op == Op::Jump {
            let Some(edge) = func.succ_edges(inst).next() else { continue };
            s.args.clear();
            for &arg in func.edge_args(edge) {
                s.args.push(remap(&s.map, arg));
            }
            let target = func.edge_target(edge);
            let new_edge = func.new_edge(target, 0, &s.args);
            func.create_inst(Function::jump_data(new_edge), va)
        } else {
            let mut data: InstData = *func.inst(inst);
            if data.op.shape() == fd_ir::Shape::Variadic {
                // Own operand storage, and an own site.
                s.args.clear();
                for &arg in func.args(inst) {
                    s.args.push(remap(&s.map, arg));
                }
                let mut aux = data.aux();
                if data.op.has_site() {
                    let site = data.site();
                    let site_data = *func.site(site);
                    let reads: Vec<fd_ir::RegId> = func.site_reads(site).to_vec();
                    aux = func.new_site(site_data, &reads).as_u32();
                }
                let args = core::mem::take(&mut s.args);
                data = func.variadic(data.op, data.sub, data.ty, &args, &[], aux);
                s.args = args;
            }
            let new = func.create_inst(data, va);
            func.append(copy, new);
            if func.op(new).shape() != fd_ir::Shape::Variadic {
                for position in 0..func.args(new).len() {
                    let arg = func.args(new)[position];
                    func.args_mut(new)[position] = remap(&s.map, arg);
                }
            }
            s.map.push((inst, new));
            log.created(new);
            continue;
        };
        func.append(copy, new);
        log.created(new);
    }
    copy
}

fn remap(map: &[(Inst, Inst)], value: Inst) -> Inst {
    map.iter().find(|&&(old, _)| old == value).map_or(value, |&(_, new)| new)
}

/// Recomputes the graph `split_one` reads.
pub(crate) fn refresh(func: &Function, s: &mut SplitScratch) {
    s.cfg.compute(func);
}

fn max_split_insts() -> usize {
    crate::knobs::knob("FD_SPLIT_MAX").and_then(|v| v.parse().ok()).unwrap_or(MAX_SPLIT_INSTS)
}
