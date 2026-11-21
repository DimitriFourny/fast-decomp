//! Duplication of small exit blocks, an optional rewrite of the function *before* structuring.
//!
//! Compilers merge the returns of a function into one block. Every early exit then jumps to a
//! join from the middle of whatever construct it is in, which no structured statement expresses:
//! the structurer has to print `goto`. Giving each such jump its own copy of the block removes
//! the join. The structurer itself never duplicates code; a pipeline that wants this calls
//! [`duplicate_exit_tails`] first and recomputes the CFG.

use fd_ir::{Block, Cfg, Edge, Function, Inst, Op, Shape};

/// Bounds of [`duplicate_exit_tails`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TailLimits {
    /// Largest block that is copied, in instructions (parameters not counted, terminator
    /// counted).
    pub max_insts: usize,
    /// Most copies made in one function.
    pub max_copies: usize,
}

impl TailLimits {
    pub const DEFAULT: TailLimits = TailLimits { max_insts: 4, max_copies: 64 };
}

impl Default for TailLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Gives every edge into a small block without successors (`Return`, `TailCall`, `Trap`,
/// `Unreachable`, `IndirectJump`) its own copy of the block, within `limits`.
///
/// The first edge keeps the original; each other edge is redirected to a new block holding
/// copies of the parameters and instructions (same provenance, own sites). Every path executes
/// the same instructions as before, so the interpreter's trace is unchanged, and the function
/// stays verifier-clean. `copies` receives one `(copy, original)` pair per new block: that list
/// is how a printer knows which blocks are duplicates. `cfg` describes `func` before the call
/// and is stale afterwards.
pub fn duplicate_exit_tails(
    func: &mut Function,
    cfg: &Cfg,
    limits: &TailLimits,
    copies: &mut Vec<(Block, Block)>,
) {
    let mut edges: Vec<Edge> = Vec::new();
    let mut renamed: Vec<(Inst, Inst)> = Vec::new();
    let mut operands: Vec<Inst> = Vec::new();
    let mut made = 0;
    // Copies are appended blocks: they are not in `cfg` and are not visited.
    for index in 1..cfg.rpo().len() {
        let block = cfg.rpo()[index];
        let incoming = cfg.pred_edges(block);
        if incoming.len() < 2
            || made + incoming.len() - 1 > limits.max_copies
            || !is_small_exit(func, block, limits)
        {
            continue;
        }
        edges.clear();
        edges.extend_from_slice(&incoming[1..]);
        for &edge in &edges {
            let copy = copy_block(func, block, &mut renamed, &mut operands);
            func.set_edge_target(edge, copy);
            copies.push((copy, block));
            made += 1;
        }
    }
}

fn is_small_exit(func: &Function, block: Block, limits: &TailLimits) -> bool {
    let Some(term) = func.terminator(block) else { return false };
    let exits =
        matches!(func.op(term), Op::Return | Op::TailCall | Op::Trap | Op::Unreachable | Op::IndirectJump);
    let insts = func.block_insts(block).skip(func.num_params(block)).take(limits.max_insts + 1).count();
    exits && insts <= limits.max_insts
}

/// Appends a block with copies of the parameters and instructions of `block`.
fn copy_block(
    func: &mut Function,
    block: Block,
    renamed: &mut Vec<(Inst, Inst)>,
    operands: &mut Vec<Inst>,
) -> Block {
    let copy = func.add_block();
    renamed.clear();
    let mut next = func.first_inst(block);
    while let Some(inst) = next {
        next = func.next_inst(inst);
        let data = *func.inst(inst);
        let new = if data.op == Op::Param {
            func.add_param(copy, data.ty)
        } else {
            let data = match data.op.shape() {
                // Operand lists live in the function's pool: the copy needs its own, and an
                // instruction with a site its own site.
                Shape::Variadic => {
                    operands.clear();
                    operands.extend_from_slice(func.args(inst));
                    let aux = if data.op.has_site() {
                        let site = data.site();
                        let facts = *func.site(site);
                        let reads = func.site_reads(site).to_vec();
                        func.new_site(facts, &reads).as_u32()
                    } else {
                        data.aux()
                    };
                    func.variadic(data.op, data.sub, data.ty, operands, &[], aux)
                }
                _ => data,
            };
            let va = func.inst_va(inst);
            func.push_inst(copy, data, va)
        };
        // Values of the block are used by its own copies; everything else dominates both.
        let lookup =
            |value: Inst| renamed.iter().find(|&&(old, _)| old == value).map_or(value, |&(_, new)| new);
        func.map_uses(new, lookup);
        renamed.push((inst, new));
    }
    copy
}

#[cfg(test)]
mod tests {
    use fd_ir::test_isa::ISA;
    use fd_ir::{Cfg, Function, HashOracle, Interp, Memory, RegState, Trace, TraceCompare};

    use super::{TailLimits, duplicate_exit_tails};
    use crate::support::generate::{Rng, random_graph};
    use crate::support::{parse, structure_checked};
    use crate::{Metrics, Options};

    fn trace(func: &Function, seed: u64) -> Trace {
        let mut trace = Trace::new();
        let regs = RegState::random(&ISA, seed);
        Interp::new().run(func, &regs, &mut Memory::new(seed), &mut HashOracle::new(seed), 2000, &mut trace);
        trace
    }

    /// Duplicates, checks the IR verifier and that every execution is unchanged.
    fn duplicated(func: &Function, limits: &TailLimits) -> (Function, usize) {
        let mut cfg = Cfg::new();
        cfg.compute(func);
        let mut copy = Function::new(&ISA);
        func.compact_into(&mut copy);
        cfg.compute(&copy);
        let mut copies = Vec::new();
        duplicate_exit_tails(&mut copy, &cfg, limits, &mut copies);
        assert_eq!(fd_ir::verify(&copy), Ok(()));
        for seed in 0..24 {
            let difference =
                trace(func, seed).first_difference(&trace(&copy, seed), &TraceCompare::default(), &ISA);
            assert_eq!(difference, None, "seed {seed}");
        }
        for &(new, original) in &copies {
            assert_eq!(copy.num_params(new), copy.num_params(original));
            assert_eq!(copy.block_insts(new).count(), copy.block_insts(original).count());
        }
        (copy, copies.len())
    }

    /// Two guards that jump to a shared cleanup-and-return block with a parameter and a call.
    const SHARED_RETURN: &str = "func @0x1000 isa=test form=ssa {
        b0:
          v0:64 = entryreg r1
          v1:64 = entryreg sp
          v2:64 = const 1
          v3:1 = eq v0, v2
          store v0, v0
          branch v3, b4(v2), b1
        b1:
          v4:64 = const 2
          v5:1 = eq v0, v4
          store v0, v4
          branch v5, b4(v4), b2
        b2:
          v6:1 = ult v0, v4
          store v4, v0
          branch v6, b3, b4(v0)
        b3:
          store v4, v4
          jump b4(v1)
        b4(v7:64):
          v8 = call v7 direct=0x2000 [r1=v7, sp=v1] -> {r0}
          v9:64 = calldef v8, r0
          return [r0=v9, sp=v1]
        }";

    #[test]
    fn shared_return_gets_one_copy_per_edge() {
        let func = parse(SHARED_RETURN);
        // Without copies the guards are inverted and nest; with them they return on the spot.
        let before = structure_checked(&func, &Options::DEFAULT);
        assert_eq!((before.metrics.c_gotos(), before.metrics.max_depth), (0, 3), "{}", before.text);
        let (copy, copies) = duplicated(&func, &TailLimits::DEFAULT);
        assert_eq!(copies, 3);
        let after = structure_checked(&copy, &Options::DEFAULT);
        assert_eq!((after.metrics.c_gotos(), after.metrics.max_depth), (0, 1), "{}", after.text);
        assert_eq!(after.metrics.blocks, before.metrics.blocks + 3);
    }

    /// Early exits from both arms of an `if` to a return block that the code after the `if`
    /// also reaches: two gotos, none once each exit has its own return.
    #[test]
    fn early_exits_from_two_arms_lose_their_gotos() {
        let func = parse(
            "func @0x1000 isa=test form=ssa {
             b0:
               v0:64 = entryreg r1
               v1:64 = const 1
               v2:1 = eq v0, v1
               store v0, v0
               branch v2, b1, b3
             b1:
               v3:1 = ult v0, v1
               store v0, v1
               branch v3, b6, b2
             b2:
               store v1, v1
               jump b5
             b3:
               v4:1 = ugt v0, v1
               store v1, v0
               branch v4, b6, b4
             b4:
               store v1, v1
               jump b5
             b5:
               v5:1 = ne v0, v1
               store v0, v0
               branch v5, b6, b7
             b6:
               return []
             b7:
               store v0, v0
               return []
             }",
        );
        let before = structure_checked(&func, &Options::DEFAULT);
        assert_eq!(before.metrics.gotos, 2, "{}", before.text);
        let (copy, copies) = duplicated(&func, &TailLimits::DEFAULT);
        assert_eq!(copies, 2);
        let after = structure_checked(&copy, &Options::DEFAULT);
        assert_eq!(after.metrics.c_gotos(), 0, "{}", after.text);
    }

    #[test]
    fn limits_are_respected() {
        let func = parse(SHARED_RETURN);
        // The block has three instructions.
        assert_eq!(duplicated(&func, &TailLimits { max_insts: 2, max_copies: 64 }).1, 0);
        assert_eq!(duplicated(&func, &TailLimits { max_insts: 3, max_copies: 64 }).1, 3);
        // All or nothing per block: three copies do not fit a budget of two.
        assert_eq!(duplicated(&func, &TailLimits { max_insts: 3, max_copies: 2 }).1, 0);
    }

    #[test]
    fn random_graphs_keep_their_behaviour_and_lose_gotos() {
        let (mut before, mut after) = (Metrics::default(), Metrics::default());
        let mut made = 0;
        for seed in 0..300u64 {
            let mut rng = Rng::new(seed);
            let n = 2 + rng.below(30);
            let func = random_graph(&mut rng, n, true, seed % 2 == 0).to_function();
            let (copy, copies) = duplicated(&func, &TailLimits::DEFAULT);
            made += copies;
            before.add(&structure_checked(&func, &Options::DEFAULT).metrics);
            after.add(&structure_checked(&copy, &Options::DEFAULT).metrics);
        }
        println!(
            "{made} copies: gotos {} -> {}, blocks {} -> {}",
            before.c_gotos(),
            after.c_gotos(),
            before.blocks,
            after.blocks
        );
        assert!(made > 150, "{made}");
        assert!(after.c_gotos() < before.c_gotos(), "{} -> {}", before.c_gotos(), after.c_gotos());
    }
}
