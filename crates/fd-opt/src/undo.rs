//! An undo log for the CFG passes in front of structuring, so that a rewrite that does not pay
//! off can be taken back without copying the function.

use fd_ir::{Block, Edge, Function, Inst, InstData, Op, Sub, Ty};

#[derive(Clone, Copy, Debug)]
enum Edit {
    /// An edge's target and arguments before a change (the arguments in `UndoLog::args`).
    Edge { edge: Edge, target: Block, start: u32, len: u32 },
    /// An instruction operand before it was replaced.
    Operand { inst: Inst, position: u32, value: Inst },
    /// An instruction the pass created and linked into a block.
    Created(Inst),
    /// A parameter the pass added.
    Param(Inst),
    /// An instruction taken out of the end of `block` (moved elsewhere, or detached). Logged
    /// from the end of the block up, so that undoing appends them back in order.
    Moved { inst: Inst, block: Block },
    /// A block the pass added.
    Block(Block),
}

/// The edits of one run of the passes, in order.
#[derive(Default)]
pub(crate) struct UndoLog {
    edits: Vec<Edit>,
    args: Vec<Inst>,
}

impl UndoLog {
    pub(crate) fn clear(&mut self) {
        self.edits.clear();
        self.args.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    /// Records `edge` as it is, before its target or arguments change.
    pub(crate) fn edge(&mut self, func: &Function, edge: Edge) {
        let start = self.args.len() as u32;
        self.args.extend_from_slice(func.edge_args(edge));
        let len = self.args.len() as u32 - start;
        self.edits.push(Edit::Edge { edge, target: func.edge_target(edge), start, len });
    }

    pub(crate) fn operand(&mut self, func: &Function, inst: Inst, position: usize) {
        let value = func.args(inst)[position];
        self.edits.push(Edit::Operand { inst, position: position as u32, value });
    }

    pub(crate) fn created(&mut self, inst: Inst) {
        self.edits.push(Edit::Created(inst));
    }

    pub(crate) fn param(&mut self, inst: Inst) {
        self.edits.push(Edit::Param(inst));
    }

    pub(crate) fn moved(&mut self, inst: Inst, block: Block) {
        self.edits.push(Edit::Moved { inst, block });
    }

    pub(crate) fn block(&mut self, block: Block) {
        self.edits.push(Edit::Block(block));
    }


    /// A point to come back to with [`undo_to`](Self::undo_to).
    pub(crate) fn mark(&self) -> usize {
        self.edits.len()
    }

    /// Takes every logged edit back, last first.
    pub(crate) fn undo(&mut self, func: &mut Function) {
        self.undo_to(func, 0);
    }

    /// Takes back the edits logged after `mark`, last first.
    pub(crate) fn undo_to(&mut self, func: &mut Function, mark: usize) {
        while self.edits.len() > mark {
            let Some(edit) = self.edits.pop() else { break };
            match edit {
                Edit::Edge { edge, target, start, len } => {
                    func.set_edge_target(edge, target);
                    while !func.edge_args(edge).is_empty() {
                        func.edge_remove_arg(edge, func.edge_args(edge).len() - 1);
                    }
                    for i in start..start + len {
                        func.edge_push_arg(edge, self.args[i as usize]);
                    }
                }
                Edit::Operand { inst, position, value } => func.args_mut(inst)[position as usize] = value,
                Edit::Created(inst) => func.remove(inst),
                Edit::Param(inst) => func.remove_param(inst),
                Edit::Moved { inst, block } => {
                    if func.inst_block(inst).is_some() {
                        func.detach(inst);
                    }
                    func.append(block, inst);
                }
                Edit::Block(block) => func.remove_block(block),
            }
        }
        if mark == 0 {
            self.args.clear();
        }
    }

    /// Keeps the edits: instructions taken out of a block and not placed elsewhere become
    /// tombstones.
    pub(crate) fn commit(&mut self, func: &mut Function) {
        for edit in self.edits.drain(..) {
            if let Edit::Moved { inst, .. } = edit
                && func.inst_block(inst).is_none()
            {
                func.replace(inst, InstData::nullary(Op::Nop, Sub::NONE, Ty::VOID, 0));
            }
        }
        self.args.clear();
    }
}
