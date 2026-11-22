//! Removal of dead values the simplifier keeps: cycles of block parameters that only feed each
//! other (a loop's pointer that nothing reads any more once the loads through it were dropped
//! under premise P7), and the pure instructions only they use. The simplifier removes by use
//! count, so a cycle stays (OPT.md, limits). The stack stage would see such a dead frame address
//! as an escape (mingw's `___chkstk_ms` probe loop) and keep every slot in memory.
//!
//! Liveness is a backward marking from every instruction that is not removable when unused
//! (`Function::is_removable_when_unused`: effects, terminators, loads, possibly trapping ops)
//! through operands and, for a live parameter, the arguments its edges pass. Everything else is
//! unused by construction and its removal changes no trace.

use fd_ir::{Cfg, Function, Inst, Op};

#[derive(Default)]
pub struct DeadScratch {
    live: Vec<bool>,
    work: Vec<Inst>,
    dead: Vec<Inst>,
}

impl DeadScratch {
    fn mark(&mut self, value: Inst) {
        if let Some(l) = self.live.get_mut(value.index())
            && !*l
        {
            *l = true;
            self.work.push(value);
        }
    }
}

/// Removes the dead parameters (with the arguments their edges pass) and the dead pure
/// instructions of `func`; returns how many instructions went. `cfg` is the control-flow graph
/// of `func`, and stays it (no block or edge is removed).
pub fn remove_dead_values(func: &mut Function, cfg: &Cfg, s: &mut DeadScratch) -> u32 {
    s.live.clear();
    s.live.resize(func.num_insts(), false);
    s.work.clear();
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            let root = func.op(inst) != Op::Param && !func.is_removable_when_unused(inst);
            if root {
                s.live[inst.index()] = true;
                for &arg in func.args(inst) {
                    s.mark(arg);
                }
            }
        }
    }
    while let Some(value) = s.work.pop() {
        if func.op(value) == Op::Param {
            let Some(block) = func.inst_block(value) else { continue };
            let Some(index) = func.block_params(block).position(|p| p == value) else { continue };
            for i in 0..cfg.pred_edges(block).len() {
                let edge = cfg.pred_edges(block)[i];
                if let Some(&arg) = func.edge_args(edge).get(index) {
                    s.mark(arg);
                }
            }
        } else {
            for i in 0..func.args(value).len() {
                let arg = func.args(value)[i];
                s.mark(arg);
            }
        }
    }
    s.dead.clear();
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            if !s.live[inst.index()] {
                s.dead.push(inst);
            }
        }
    }
    if s.dead.is_empty() {
        return 0;
    }
    // Edge arguments of dead parameters first (positions from the last parameter down, so that the
    // indices of the earlier ones stay valid), then the instructions.
    for i in (0..s.dead.len()).rev() {
        let param = s.dead[i];
        if func.op(param) != Op::Param {
            continue;
        }
        let Some(block) = func.inst_block(param) else { continue };
        let Some(index) = func.block_params(block).position(|p| p == param) else { continue };
        for j in 0..cfg.pred_edges(block).len() {
            let edge = cfg.pred_edges(block)[j];
            if index < func.edge_args(edge).len() {
                func.edge_remove_arg(edge, index);
            }
        }
        func.remove_param(param);
    }
    for &inst in &s.dead {
        if func.inst_block(inst).is_some() {
            func.remove(inst);
        }
    }
    s.dead.len() as u32
}
