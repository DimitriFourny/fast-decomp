//! Which blocks may be evaluated inside a condition.

use fd_core::BitSet;
use fd_ir::{Block, Function, Inst, Op};

/// Computes the *condition blocks* of `func`: the blocks that end in a `Branch` and whose
/// other instructions can be printed as part of the branch condition.
///
/// A block qualifies when every instruction between its parameters and its `Branch`
///
/// - is a pure instruction that cannot trap, a projection or a pure intrinsic
///   (`Function::is_removable_when_unused`), or a `Load`, and
/// - defines a value that is used only inside the block and by no block argument.
///
/// So the block has no store, call, unknown effect, `TrapIf` or division, and nothing it
/// computes is needed once its branch is decided. A `Load` is accepted because a condition
/// operand is evaluated exactly when the original block runs and no instruction with an effect
/// can stand between the loads of the block and its branch; a load whose value does not reach
/// the condition is dead and is dropped under premise P7.
///
/// Parameters are not instructions of the body: a block with parameters can qualify. Whether it
/// may be a later operand of a short-circuit condition (which needs a block without parameters)
/// is decided by the caller.
pub fn condition_blocks(func: &Function, set: &mut BitSet<Block>) {
    set.reset(func.num_blocks());
    let mut any = false;
    for block in func.blocks() {
        if is_candidate(func, block) {
            set.insert(block);
            any = true;
        }
    }
    if !any {
        return;
    }
    // Remove the candidates whose values escape.
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            for &value in func.args(inst) {
                if escapes(func, value, block, false) {
                    set.remove(defining_block(func, value));
                }
            }
            for edge in func.succ_edges(inst) {
                for &value in func.edge_args(edge) {
                    if escapes(func, value, block, true) {
                        set.remove(defining_block(func, value));
                    }
                }
            }
        }
    }
}

fn is_candidate(func: &Function, block: Block) -> bool {
    let Some(term) = func.terminator(block) else { return false };
    if func.op(term) != Op::Branch {
        return false;
    }
    func.block_insts(block)
        .skip(func.num_params(block))
        .all(|inst| inst == term || func.op(inst) == Op::Load || func.is_removable_when_unused(inst))
}

fn defining_block(func: &Function, value: Inst) -> Block {
    func.inst_block(value).unwrap_or(Block::NONE)
}

/// Whether this use of `value` needs it outside the evaluation of its block's condition.
fn escapes(func: &Function, value: Inst, user: Block, is_edge_arg: bool) -> bool {
    if func.op(value) == Op::Param {
        return false;
    }
    is_edge_arg || func.inst_block(value) != Some(user)
}
