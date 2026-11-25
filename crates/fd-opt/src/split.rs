//! Node splitting: a small join block that computes nothing observable is copied once per
//! predecessor, so that each copy has a single way in. Two joins that cross (a jump past a
//! block that other paths share) then no longer cross.
//! `docs/internals/OPT.md` section 5 states the conditions.

use fd_core::BitSet;
use fd_ir::{Block, Cfg, Function, Inst, InstData, Op};

use crate::undo::UndoLog;

/// Largest block copied: instructions besides its parameters and its terminator.
const MAX_SPLIT_INSTS: usize = 16;
/// Instructions with an effect (stores, calls, unknown effects, possible traps) in a block that
/// is copied. A copy repeats the block's text in every way in: one statement repeated reads as
/// well as a jump that skips it, more is a sequence the text should state once (the exit tails
/// the structurer copies have none, `fd_structure`'s `TAIL_EFFECTS`).
const MAX_SPLIT_EFFECTS: u32 = 1;
/// Most predecessors of a block that is copied.
const MAX_SPLIT_PREDS: usize = 8;

#[derive(Default)]
pub(crate) struct SplitScratch {
    cfg: Cfg,
    escapes: BitSet<Inst>,
    /// Old instruction of the block being copied → its copy (pairs, in block order).
    map: Vec<(Inst, Inst)>,
    args: Vec<Inst>,
    reads: Vec<fd_ir::RegId>,
    /// Every instruction copied (parameters included) and its copy, one range per copied block.
    pub(crate) copied: Vec<(Inst, Inst)>,
    pub(crate) copy_ranges: Vec<(u32, u32)>,
}

/// Copies every small side-effect-free join block that jumps to another join once per
/// predecessor beyond the first; returns the number of copies made. `budget` bounds the
/// instructions copied.
/// Prepares `s` for [`splittable`] on the function as it is.
pub(crate) fn prepare(func: &Function, s: &mut SplitScratch) {
    s.cfg.compute(func);
    crate::merge::compute_escapes(func, &mut s.escapes);
}

impl SplitScratch {
    /// Forgets the last `count` copies recorded (taken back).
    pub(crate) fn drop_last(&mut self, count: usize) {
        let keep = self.copy_ranges.len().saturating_sub(count);
        let first = self.copy_ranges.get(keep).map_or(self.copied.len(), |&(start, _)| start as usize);
        self.copy_ranges.truncate(keep);
        self.copied.truncate(first);
    }
}

/// Copies `block` once per predecessor beyond the first (its predecessors as `s.cfg` has them).
pub(crate) fn split_one(
    func: &mut Function,
    s: &mut SplitScratch,
    log: &mut UndoLog,
    block: Block,
    budget: &mut usize,
) -> u32 {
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
/// to another join and holds at most `MAX_SPLIT_EFFECTS` instructions with an effect, whose
/// values are used in the block itself or as its jump's arguments.
pub(crate) fn splittable(func: &Function, s: &SplitScratch, block: Block) -> bool {
    if block == func.entry() {
        return false;
    }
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
    let mut effects = 0;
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
        // Anything runs once per path in a copy as in the original, effects included; an
        // `undef` is one unknown value per instruction (a copy would be another), a shuffle's
        // table is not copied.
        let copyable = !matches!(op, Op::Undef | Op::Shuffle | Op::EntryReg);
        if op != Op::Load && !func.is_removable_when_unused(inst) {
            effects += 1;
            if effects > MAX_SPLIT_EFFECTS {
                return false;
            }
        }
        if !copyable || body > MAX_SPLIT_INSTS || s.escapes.contains(inst) {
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
    let first = s.copied.len() as u32;
    let mut last = None;
    let mut params = func.first_inst(block).filter(|&first| func.op(first) == Op::Param);
    while let Some(param) = params {
        params = func.next_inst(param).filter(|&next| func.op(next) == Op::Param);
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
                    s.reads.clear();
                    s.reads.extend_from_slice(func.site_reads(site));
                    aux = func.new_site(site_data, &s.reads).as_u32();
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
    s.copied.extend_from_slice(&s.map);
    s.copy_ranges.push((first, s.copied.len() as u32 - first));
    copy
}

fn remap(map: &[(Inst, Inst)], value: Inst) -> Inst {
    map.iter().find(|&&(old, _)| old == value).map_or(value, |&(_, new)| new)
}
