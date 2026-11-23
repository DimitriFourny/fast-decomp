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
    condition_blocks_with(func, set, &mut BitSet::new());
}

/// [`condition_blocks`] with a caller-provided scratch set, so that nothing is allocated.
pub fn condition_blocks_with(func: &Function, set: &mut BitSet<Block>, escaped: &mut BitSet<Block>) {
    set.reset(func.num_blocks());
    escaped.reset(func.num_blocks());
    // One pass: a block is a candidate when its body is pure; the block of a value used in
    // another block, or as a block argument, is noted and removed at the end.
    let escape = |value: Inst, escaped: &mut BitSet<Block>| {
        if let Some(block) = func.inst_block(value)
            && func.op(value) != Op::Param
        {
            escaped.insert(block);
        }
    };
    for block in func.blocks() {
        let mut pure = true;
        let mut previous_pure = true;
        let mut last = None;
        for inst in func.block_insts(block) {
            for &value in func.args(inst) {
                // (One look at the value's block: `escape` without its second.)
                if let Some(home) = func.inst_block(value)
                    && home != block
                    && func.op(value) != Op::Param
                {
                    escaped.insert(home);
                }
            }
            let op = func.op(inst);
            // `pure` covers the instructions before `inst`: at the end, all but the terminator.
            previous_pure = pure;
            pure &= op == Op::Param || op == Op::Load || func.is_removable_when_unused(inst);
            last = Some(inst);
        }
        let Some(term) = last else { continue };
        for edge in func.succ_edges(term) {
            for &value in func.edge_args(edge) {
                escape(value, escaped);
            }
        }
        if previous_pure && func.op(term) == Op::Branch {
            set.insert(block);
        }
    }
    set.subtract(escaped);
}

#[cfg(test)]
mod tests {
    use fd_core::BitSet;
    use fd_ir::Block;

    use super::condition_blocks;
    use crate::support::parse;

    fn condition_set(text: &str, blocks: usize) -> Vec<bool> {
        let func = parse(text);
        let mut set = BitSet::new();
        condition_blocks(&func, &mut set);
        (0..blocks).map(|block| set.contains(Block::from_u32(block as u32))).collect()
    }

    /// Whether each of the blocks b1.. is a condition block, given the instructions before its
    /// branch (`{c}` names the block's condition value). The blocks form a chain after b0.
    fn qualify(bodies: &[&str]) -> Vec<bool> {
        let mut text = String::from(
            "func @0x0 isa=test form=ssa {\nb0:\n  v0:64 = entryreg r1\n  v1:1 = const 1\n  jump b1\n",
        );
        for (index, body) in bodies.iter().enumerate() {
            let (block, cond) = (index + 1, format!("v{}", 101 + index));
            let body = body.replace("{c}", &cond);
            text += &format!("b{block}:\n{body}  branch {cond}, b{}, b{}\n", block + 1, bodies.len() + 1);
        }
        text += &format!("b{}:\n  return []\n}}\n", bodies.len() + 1);
        condition_set(&text, bodies.len() + 1).split_off(1)
    }

    #[test]
    fn pure_bodies_qualify() {
        let result = qualify(&[
            "  v10:64 = const 5\n  {c}:1 = eq v0, v10\n",
            // Arithmetic and a load that feed the condition.
            "  v20:64 = add v0, v0\n  v21:64 = load v20\n  {c}:1 = ult v21, v0\n",
            // A value that nothing uses does not matter.
            "  v30:64 = add v0, v0\n  {c}:1 = eq v0, v0\n",
        ]);
        assert_eq!(result, [true, true, true]);
    }

    #[test]
    fn effects_and_traps_disqualify() {
        let result = qualify(&[
            "  store v0, v0\n  {c}:1 = eq v0, v0\n",
            "  v20 = call v0 [] -> {}\n  {c}:1 = eq v0, v0\n",
            "  v30:64 = udiv v0, v0\n  {c}:1 = eq v30, v0\n",
            "  trapif.de v1\n  {c}:1 = eq v0, v0\n",
            "  v50 = unknown unlifted mem=none [] -> {}\n  {c}:1 = eq v0, v0\n",
        ]);
        assert_eq!(result, [false; 5]);
    }

    #[test]
    fn values_needed_in_another_block_disqualify() {
        let result = qualify(&[
            "  v10:64 = add v0, v0\n  {c}:1 = eq v10, v0\n",
            // Uses the value of the block before.
            "  {c}:1 = eq v10, v0\n",
        ]);
        assert_eq!(result, [false, true]);
    }

    #[test]
    fn parameters_are_not_values_of_the_body() {
        // b1 passes its parameter on and qualifies; b2 passes a computed value and does not.
        let text = "func @0x0 isa=test form=ssa {
            b0:
              v0:64 = entryreg r1
              jump b1(v0)
            b1(v1:64):
              v2:1 = eq v1, v0
              branch v2, b2, b3(v1)
            b2:
              v3:64 = add v0, v0
              v4:1 = eq v3, v0
              branch v4, b3(v3), b3(v0)
            b3(v5:64):
              return []
            }";
        assert_eq!(condition_set(text, 4), [false, true, false, false]);
    }
}
