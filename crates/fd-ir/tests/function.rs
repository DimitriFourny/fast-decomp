//! The function container (layout edits, pools, compaction, reuse), the CFG utilities and `Uses`.

use fd_ir::test_isa::{ISA, R0, R1, R2, SP};
use fd_ir::*;

fn parsed(body: &str, form: &str) -> Function {
    let text = format!("func @0x1000 isa=test form={form} {{\n{body}}}\n");
    parse(&text, &ISA).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

fn ops(func: &Function, block: Block) -> Vec<Op> {
    func.block_insts(block).map(|inst| func.op(inst)).collect()
}

#[test]
fn layout_edits() {
    let mut func = parsed("b0:\n  v0:64 = getreg r0\n  v1:64 = not v0\n  setreg r1, v1\n  trap.ud\n", "reg");
    let b0 = func.entry();
    let insts: Vec<Inst> = func.block_insts(b0).collect();
    assert_eq!((func.num_insts(), func.num_live_insts()), (4, 4));
    assert_eq!(func.first_inst(b0), Some(insts[0]));
    assert_eq!(func.last_inst(b0), Some(insts[3]));
    assert_eq!(func.terminator(b0), Some(insts[3]));
    assert_eq!((func.prev_inst(insts[0]), func.next_inst(insts[0])), (None, Some(insts[1])));
    assert_eq!((func.prev_inst(insts[3]), func.next_inst(insts[3])), (Some(insts[2]), None));
    assert_eq!(func.inst_block(insts[2]), Some(b0));

    // Insert at the front, in the middle and after the last instruction.
    let front = func.create_inst(InstData::konst(Ty::I8, 1), Va(0x10));
    assert_eq!(func.inst_block(front), None);
    func.insert_before(front, insts[0]);
    let middle = func.create_inst(InstData::unary(Op::Neg, Sub::NONE, Ty::I64, insts[1], 0), SYNTHETIC);
    func.insert_after(middle, insts[1]);
    let tail = func.create_inst(InstData::nullary(Op::Unreachable, Sub::NONE, Ty::VOID, 0), SYNTHETIC);
    func.insert_after(tail, insts[3]);
    assert_eq!(
        ops(&func, b0),
        [Op::Const, Op::GetReg, Op::Not, Op::Neg, Op::SetReg, Op::Trap, Op::Unreachable]
    );
    assert_eq!((func.first_inst(b0), func.last_inst(b0)), (Some(front), Some(tail)));
    assert_eq!(func.inst_va(front), Va(0x10));
    assert_eq!(func.num_live_insts(), 7);

    // Detach keeps the data and lets the instruction move; remove leaves a tombstone.
    func.detach(middle);
    assert_eq!((func.inst_block(middle), func.op(middle)), (None, Op::Neg));
    func.insert_before(middle, insts[3]);
    func.remove(tail);
    func.remove(front);
    assert_eq!(ops(&func, b0), [Op::GetReg, Op::Not, Op::SetReg, Op::Neg, Op::Trap]);
    assert_eq!((func.op(tail), func.ty(tail), func.inst_block(tail)), (Op::Nop, Ty::VOID, None));
    assert_eq!((func.num_insts(), func.num_live_insts()), (7, 5));
    assert_eq!((func.first_inst(b0), func.last_inst(b0)), (Some(insts[0]), Some(insts[3])));

    // Replace keeps id, position and provenance.
    func.set_inst_va(insts[1], Va(0x44));
    func.replace(insts[1], InstData::binary(Op::Add, Sub::NONE, Ty::I64, insts[0], insts[0], 0));
    assert_eq!(ops(&func, b0), [Op::GetReg, Op::Add, Op::SetReg, Op::Neg, Op::Trap]);
    assert_eq!(func.args(insts[1]), [insts[0], insts[0]]);
    assert_eq!(func.inst_va(insts[1]), Va(0x44));
    func.args_mut(middle)[0] = insts[0];
    assert_eq!(func.args(middle), [insts[0]]);
    assert_eq!(verify(&func), Ok(()));

    // Removing the only instruction of a block empties it.
    let block = func.add_block();
    let only = func.push_inst(block, InstData::nullary(Op::Trap, Sub::NONE, Ty::VOID, 0), SYNTHETIC);
    func.remove(only);
    assert_eq!((func.first_inst(block), func.last_inst(block), func.terminator(block)), (None, None, None));
}

#[test]
fn parameters_and_edge_arguments() {
    let mut func = parsed(
        "b0:\n  v0:64 = entryreg r0\n  v1:1 = entryreg zf\n  branch v1, b1, b1\nb1:\n  v2:64 = const 7\n  return [r0=v2]\n",
        "ssa",
    );
    let (b0, b1) = (func.entry(), func.blocks().nth(1).unwrap());
    let entry: Vec<Inst> = func.block_insts(b0).collect();
    let edges: Vec<Edge> = func.block_succs(b0).collect();
    assert_eq!(edges.len(), 2);
    assert_eq!(func.succ_edges(entry[2]).collect::<Vec<_>>(), edges);

    // Parameters go after the existing ones, before the body.
    let p0 = func.add_param(b1, Ty::I64);
    let p1 = func.add_param(b1, Ty::I1);
    assert_eq!(func.block_params(b1).collect::<Vec<_>>(), [p0, p1]);
    assert_eq!(ops(&func, b1), [Op::Param, Op::Param, Op::Const, Op::Return]);
    assert_eq!(func.num_params(b1), 2);
    // Arguments are appended per edge; lists grow without disturbing other pool data.
    for &edge in &edges {
        func.edge_push_arg(edge, entry[0]);
        func.edge_push_arg(edge, entry[1]);
    }
    assert_eq!(func.edge_args(edges[0]), [entry[0], entry[1]]);
    assert_eq!(verify(&func), Ok(()));
    let mut last = p1;
    for i in 0..40 {
        // With the last parameter known the insertion does not walk the parameter list.
        last = if i % 2 == 0 {
            func.add_param(b1, Ty::I64)
        } else {
            func.add_param_after(b1, Ty::I64, Some(last))
        };
        assert_eq!(func.block_params(b1).last(), Some(last));
        func.edge_push_arg(edges[0], entry[0]);
        func.edge_push_arg(edges[1], if i % 2 == 0 { entry[0] } else { p0 });
    }
    assert_eq!(func.edge_args(edges[0]).len(), 42);
    assert_eq!(func.edge_args(edges[1])[..4], [entry[0], entry[1], entry[0], p0]);
    assert_eq!(func.args(entry[2]), [entry[1]]);
    let ret = func.terminator(b1).unwrap();
    assert_eq!(func.args(ret).len(), 1);
    assert_eq!(verify(&func).unwrap_err().len(), 1, "p0 does not dominate b0"); // the edge argument `p0`

    // Removing a parameter and its argument on every edge.
    let third = func.block_params(b1).nth(2).unwrap();
    func.remove_param(third);
    for &edge in &edges {
        func.edge_remove_arg(edge, 2);
    }
    assert_eq!(func.num_params(b1), 41);
    assert_eq!(func.edge_args(edges[1])[..3], [entry[0], entry[1], p0]);
    func.edge_args_mut(edges[1])[2] = entry[0];
    func.map_uses(entry[2], |value| if value == p0 { entry[0] } else { value });
    assert_eq!(verify(&func), Ok(()));
    // Retargeting an edge.
    let other = func.add_block();
    func.set_edge_target(edges[1], other);
    assert_eq!(func.edge_target(edges[1]), other);
    assert_eq!(func.edge(edges[0]).target, b1);

    let mut uses = Vec::new();
    func.for_each_use(entry[2], |value| uses.push(value));
    assert_eq!(uses.len(), 1 + 41 + 41);
}

#[test]
fn sites_constants_and_tables() {
    let mut func = Function::new(&ISA);
    let mut b = Builder::new(&mut func);
    let block = b.new_block();
    b.switch_to(block);
    let target = b.iconst(Ty::I64, 0x2000);
    let call = b.call(target, SiteData::call(None, false, RegSet::from_regs(&[R0])), &[R1, R2, SP], &[]);
    let wide = b.const_value(&Value::ones(Ty::I256));
    let narrow = b.const_value(&Value::new(Ty::I256, 9));
    let vector = b.get_reg(fd_ir::test_isa::V0);
    let shuffled = b.shuffle(Lane::X32, vector, vector, &[3, 2, 1, 0]);
    b.trap(TrapKind::Halt);

    let site = func.inst(call).site();
    assert_eq!(func.site_reads(site), [R1, R2, SP]);
    assert_eq!(func.num_sites(), 1);
    // Narrowing the read list and changing site facts in place.
    func.set_site_reads(site, &[R1]);
    func.site_mut(site).target = Some(Va(0x2000));
    func.site_mut(site).writes.insert(R1);
    assert_eq!(func.site_reads(site), [R1]);
    assert_eq!(func.site(site).writes, RegSet::from_regs(&[R0, R1]));
    assert_eq!(func.to_string().lines().nth(3).unwrap(), "  v1 = call v0 direct=0x2000 [r1] -> {r0, r1}");

    assert_eq!((func.op(wide), func.op(narrow)), (Op::ConstWide, Op::Const));
    assert_eq!(func.const_value(wide), Some(Value::ones(Ty::I256)));
    assert_eq!(func.const_value(narrow), Some(Value::new(Ty::I256, 9)));
    assert_eq!(
        (func.const_u64(wide), func.const_u64(narrow), func.const_u64(target)),
        (None, Some(9), Some(0x2000))
    );
    assert_eq!((func.const_value(call), func.const_u64(vector)), (None, None));
    assert_eq!(func.shuffle_table(shuffled), [3, 2, 1, 0]);
    assert_eq!(func.shuffle_table(vector), [0u8; 0]);
    assert_eq!(func.inst(target).imm(), 0x2000);
    assert_eq!(InstData::konst(Ty::I8, 0x1ff).imm(), 0xff);
    assert_eq!(verify(&func), Ok(()));
}

#[test]
fn removability_is_decided_in_one_place() {
    let func = parsed(
        "b0:
  v0:64 = entryreg r0
  v1:64 = add v0, v0
  v2:64 = udiv v0, v1
  v3:64 = load v0
  v4:64 = undef.value
  v5:32 = trunc v0
  v6:8 = trunc v0
  v7 = intrinsic crc32(v5, v6)
  v8:32 = result v7, 0
  v9 = intrinsic rdtsc()
  v10 = call v0 [] -> {r0}
  v11:64 = calldef v10, r0
  v12 = unknown other mem=none [] -> {zf}
  v13:1 = effectdef v12, zf
  store v0, v0
  trapif.de v13
  jump b1(v0)
b1(v17:64):
  return []
",
        "ssa",
    );
    assert_eq!(verify(&func), Ok(()));
    let removable: Vec<usize> = func
        .blocks()
        .flat_map(|block| func.block_insts(block).collect::<Vec<_>>())
        .filter(|&inst| func.is_removable_when_unused(inst))
        .map(|inst| inst.index())
        .collect();
    // entryreg, add, undef, both truncs, the pure intrinsic and its result, calldef, effectdef.
    assert_eq!(removable, [0, 1, 4, 5, 6, 7, 8, 11, 13]);
}

#[test]
fn compaction_drops_garbage_and_renumbers() {
    let mut func = parsed(
        "b0:
  v0:64 = entryreg r0
  v1:64 = const 1
  v2:64 = add v0, v1
  v3:256 = const 0x10000000000000000000000000000000000000000
  v4:128 = entryreg v0
  v5:128 = shuffle.x64 v4, v4, [1, 0]
  v6 = call v0 [r1=v2] -> {r0}
  v7:64 = calldef v6, r0
  jump b1(v2)
b1(v8:64):
  switch v8, 3 => b2, default => b3(v8)
b2:
  trap.ud
b3(v9:64):
  return [r0=v9]
",
        "ssa",
    );
    let before = func.clone();
    // Leave garbage behind: removed instructions, a removed block, dead pool ranges.
    let blocks: Vec<Block> = func.blocks().collect();
    let dead = func.create_inst(InstData::konst(Ty::I64, 5), SYNTHETIC);
    func.insert_before(dead, func.first_inst(blocks[0]).unwrap());
    func.remove(dead);
    let junk = func.add_block();
    func.push_inst(junk, InstData::nullary(Op::Trap, Sub::NONE, Ty::VOID, 0), SYNTHETIC);
    func.remove_block(junk);
    assert!(!func.is_block_live(junk) && func.is_block_live(blocks[0]));
    assert_eq!((func.num_blocks(), func.num_live_blocks()), (5, 4));
    let jump = func.terminator(blocks[0]).unwrap();
    let edge = func.succ_edges(jump).next().unwrap();
    for _ in 0..9 {
        func.edge_push_arg(edge, jump);
        func.edge_remove_arg(edge, 1);
    }
    assert!(func.structural_eq(&before));

    let mut compact = Function::new(&ISA);
    func.compact_into(&mut compact);
    assert!(compact.structural_eq(&before));
    assert_eq!(compact.num_insts(), compact.num_live_insts());
    assert_eq!(compact.num_blocks(), 4);
    assert_eq!(verify(&compact), Ok(()));
    assert_eq!(compact.to_string(), before.to_string());
    assert!(compact.allocated_bytes() > 0);
    // Compaction into a function that already holds something else replaces it.
    let mut other = parsed("b0:\n  trap.ud\n", "reg");
    compact.compact_into(&mut other);
    assert!(other.structural_eq(&before));
}

#[test]
fn clear_keeps_every_allocation() {
    let build = |func: &mut Function| {
        func.form = Form::Ssa;
        func.va = Va(0x4000);
        let mut b = Builder::new(func);
        let blocks: Vec<Block> = (0..50).map(|_| b.new_block()).collect();
        for (i, &block) in blocks.iter().enumerate() {
            b.switch_to(block);
            b.set_va(Va(0x4000 + i as u64));
            let x = if i == 0 { b.entry_reg(R1) } else { b.iconst(Ty::I64, i as u64) };
            let wide = b.const_value(&Value::ones(Ty::I128));
            let swapped = b.shuffle(Lane::X64, wide, wide, &[1, 0]);
            let low = b.extract(Ty::I64, swapped, 0);
            let sum = b.add(x, low);
            let call = b.call(sum, SiteData::call(None, false, RegSet::from_regs(&[R0])), &[R1], &[sum]);
            let r0 = b.call_def(call, R0);
            match blocks.get(i + 1) {
                Some(&next) => {
                    let cond = b.icmp(IntCC::Ult, r0, x);
                    b.branch(cond, next, next);
                }
                None => {
                    b.ret(&[R0], &[r0]);
                }
            }
        }
    };
    let mut func = Function::new(&ISA);
    build(&mut func);
    assert_eq!(verify(&func), Ok(()));
    let reference = func.clone();
    let bytes = func.allocated_bytes();
    for _ in 0..3 {
        func.clear();
        assert_eq!(
            (func.num_insts(), func.num_blocks(), func.num_live_insts(), func.num_sites()),
            (0, 0, 0, 0)
        );
        assert!(func.entry().is_none());
        assert_eq!(func.form, Form::Register);
        assert_eq!(func.allocated_bytes(), bytes);
        build(&mut func);
        assert_eq!(func.allocated_bytes(), bytes, "rebuilding the same function must not allocate");
        assert!(func.structural_eq(&reference));
    }
}

/// Builds a function whose block `i` has the given successors (0: trap, 1: jump, 2: branch,
/// more: switch).
fn graph(succs: &[&[usize]]) -> Function {
    let mut func = Function::new(&ISA);
    let mut b = Builder::new(&mut func);
    let blocks: Vec<Block> = succs.iter().map(|_| b.new_block()).collect();
    for (i, targets) in succs.iter().enumerate() {
        b.switch_to(blocks[i]);
        match **targets {
            [] => {
                b.trap(TrapKind::Halt);
            }
            [t] => {
                b.jump(blocks[t]);
            }
            [t, f] => {
                let cond = b.iconst(Ty::I1, 1);
                b.branch(cond, blocks[t], blocks[f]);
            }
            [ref cases @ .., default] => {
                let selector = b.iconst(Ty::I64, 0);
                let cases: Vec<(u64, Block)> =
                    cases.iter().enumerate().map(|(n, &t)| (n as u64, blocks[t])).collect();
                b.switch(selector, &cases, blocks[default]);
            }
        }
    }
    func
}

fn block(index: usize) -> Block {
    Block::from_u32(index as u32)
}

fn indices(blocks: &[Block]) -> Vec<usize> {
    blocks.iter().map(|b| b.index()).collect()
}

#[test]
fn cfg_predecessors_and_reverse_postorder() {
    // 0 -> 1, 2; 1 -> 3; 2 -> 3, 2; 3 -> 1, 4, 4 (switch); 4 exits; 5 -> 3 is unreachable.
    let func = graph(&[&[1, 2], &[3], &[3, 2], &[1, 4, 4], &[], &[3]]);
    assert_eq!(verify(&func), Ok(()));
    let mut cfg = Cfg::new();
    cfg.compute(&func);
    assert_eq!(indices(cfg.preds(block(0))), [0usize; 0]);
    assert_eq!(indices(cfg.preds(block(1))), [0, 3]);
    assert_eq!(indices(cfg.preds(block(2))), [0, 2]);
    assert_eq!(indices(cfg.preds(block(3))), [1, 2, 5]);
    assert_eq!(indices(cfg.preds(block(4))), [3, 3]);
    // Predecessor edges are the edges themselves.
    for target in 0..6 {
        let edges = cfg.pred_edges(block(target));
        assert_eq!(edges.len(), cfg.preds(block(target)).len());
        for (&edge, &pred) in edges.iter().zip(cfg.preds(block(target))) {
            assert_eq!(func.edge_target(edge), block(target));
            assert!(func.block_succs(pred).any(|e| e == edge));
        }
    }
    // Depth-first from the entry, successors in edge order: postorder 4 3 1 2 0.
    assert_eq!(indices(cfg.rpo()), [0, 2, 1, 3, 4]);
    assert_eq!(cfg.rpo_index(block(0)), Some(0));
    assert_eq!(cfg.rpo_index(block(3)), Some(3));
    assert_eq!(cfg.rpo_index(block(5)), None);
    assert!(cfg.is_reachable(block(4)) && !cfg.is_reachable(block(5)));
    // An RPO property: every edge that is not a back edge goes forward in the order.
    // Recomputing for another function reuses the buffers.
    let small = graph(&[&[0]]);
    cfg.compute(&small);
    assert_eq!(indices(cfg.rpo()), [0]);
    assert_eq!(indices(cfg.preds(block(0))), [0]);
    cfg.compute(&Function::new(&ISA));
    assert!(cfg.rpo().is_empty());
}

#[test]
fn dominator_tree_on_known_graphs() {
    let mut cfg = Cfg::new();
    let mut dom = DomTree::new();
    fn idoms(func: &Function, cfg: &mut Cfg, dom: &mut DomTree) -> Vec<Option<usize>> {
        cfg.compute(func);
        dom.compute(func, cfg);
        (0..func.num_blocks()).map(|i| dom.idom(block(i)).map(|b| b.index())).collect()
    }
    // Diamond with a loop on one arm.
    let diamond = graph(&[&[1, 2], &[3], &[2, 3], &[]]);
    assert_eq!(idoms(&diamond, &mut cfg, &mut dom), [None, Some(0), Some(0), Some(0)]);
    // The irreducible example of the Cooper-Harvey-Kennedy paper (figure 4), nodes renumbered
    // 5 -> 0, 4 -> 1, 3 -> 2, 2 -> 3, 1 -> 4: every node is immediately dominated by the entry.
    let irreducible = graph(&[&[2, 1], &[4], &[3], &[4], &[3]]);
    assert_eq!(idoms(&irreducible, &mut cfg, &mut dom), [None, Some(0), Some(0), Some(0), Some(0)]);
    // A chain into a loop with an exit, and an unreachable block.
    let nested = graph(&[&[1], &[2], &[3, 5], &[4], &[2], &[], &[1]]);
    assert_eq!(idoms(&nested, &mut cfg, &mut dom), [None, Some(0), Some(1), Some(2), Some(3), Some(2), None]);
    let dominates = |a: usize, b: usize| dom.dominates(block(a), block(b), &cfg);
    assert!(dominates(0, 5) && dominates(2, 4) && dominates(2, 5) && dominates(3, 4) && dominates(4, 4));
    assert!(!dominates(4, 2) && !dominates(3, 5) && !dominates(5, 4) && !dominates(1, 0));
    assert!(dominates(6, 6) && !dominates(6, 1) && !dominates(0, 6));
    // Children come in reverse postorder: the depth-first walk finishes 3 (and 4) before 5.
    assert_eq!(indices(dom.children(block(2))), [5, 3]);
    assert_eq!(indices(dom.children(block(5))), [0usize; 0]);
    assert_eq!(indices(dom.children(block(6))), [0usize; 0]);
    assert_eq!(indices(dom.children(Block::from_u32(99))), [0usize; 0]);
    assert_eq!(dom.idom(Block::from_u32(99)), None);
    // An empty function.
    assert_eq!(idoms(&Function::new(&ISA), &mut cfg, &mut dom), [None; 0]);
}

#[test]
fn dominator_tree_of_deep_shapes() {
    // Nested `if`s sharing one exit and nested loops: depth 20,000 (quadratic for the iterative
    // algorithm, a few milliseconds here).
    let n = 20_000;
    let ifs: Vec<Vec<usize>> =
        (0..=n).map(|i| if i < n { vec![i + 1, n + 1] } else { vec![n + 1] }).chain([vec![]]).collect();
    let slices: Vec<&[usize]> = ifs.iter().map(Vec::as_slice).collect();
    let func = graph(&slices);
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    cfg.compute(&func);
    dom.compute(&func, &cfg);
    assert_eq!(dom.idom(block(n + 1)), Some(block(0)));
    assert_eq!(dom.idom(block(n)), Some(block(n - 1)));
    assert!(dom.dominates(block(17), block(n), &cfg) && !dom.dominates(block(n), block(n + 1), &cfg));
    // Heads 0..n, latches n..2n: latch i repeats head i or goes on to latch i - 1, then the exit.
    let mut loops: Vec<Vec<usize>> =
        (0..n).map(|i| vec![if i + 1 < n { i + 1 } else { 2 * n - 1 }]).collect();
    for i in 0..n {
        loops.push(vec![i, if i == 0 { 2 * n } else { n + i - 1 }]);
    }
    loops.push(vec![]);
    let slices: Vec<&[usize]> = loops.iter().map(Vec::as_slice).collect();
    let func = graph(&slices);
    cfg.compute(&func);
    dom.compute(&func, &cfg);
    assert_eq!(dom.idom(block(2 * n - 1)), Some(block(n - 1)));
    assert_eq!(dom.idom(block(n)), Some(block(n + 1)));
    assert_eq!(dom.idom(block(2 * n)), Some(block(n)));
    assert_eq!(dom.idom(block(5)), Some(block(4)));
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

#[test]
fn dominators_match_the_set_based_definition_on_random_graphs() {
    let mut rng = Rng(1);
    let mut cfg = Cfg::new();
    let mut dom = DomTree::new();
    for _ in 0..2_000 {
        let n = 1 + rng.below(32);
        let succs: Vec<Vec<usize>> =
            (0..n).map(|_| (0..rng.below(4)).map(|_| rng.below(n)).collect()).collect();
        let slices: Vec<&[usize]> = succs.iter().map(Vec::as_slice).collect();
        let func = graph(&slices);
        cfg.compute(&func);
        dom.compute(&func, &cfg);

        // Reachability, then dominator sets by the textbook fixpoint: dom(b) = {b} + meet of preds.
        let mut reachable = vec![false; n];
        let mut stack = vec![0];
        while let Some(b) = stack.pop() {
            if !std::mem::replace(&mut reachable[b], true) {
                stack.extend(&succs[b]);
            }
        }
        let mut sets: Vec<Vec<bool>> =
            (0..n).map(|b| if b == 0 { (0..n).map(|x| x == 0).collect() } else { vec![true; n] }).collect();
        let mut changed = true;
        while changed {
            changed = false;
            for b in (1..n).filter(|&b| reachable[b]) {
                let mut new = vec![true; n];
                for p in (0..n).filter(|&p| reachable[p] && succs[p].contains(&b)) {
                    for x in 0..n {
                        new[x] &= sets[p][x];
                    }
                }
                new[b] = true;
                changed |= new != sets[b];
                sets[b] = new;
            }
        }
        for b in 0..n {
            assert_eq!(cfg.is_reachable(block(b)), reachable[b]);
            for a in 0..n {
                let expected = a == b || (reachable[a] && reachable[b] && sets[b][a]);
                assert_eq!(dom.dominates(block(a), block(b), &cfg), expected, "{a} dom {b} in {succs:?}");
            }
            // The immediate dominator is the strict dominator dominated by all the others.
            let strict: Vec<usize> = (0..n).filter(|&a| a != b && reachable[b] && sets[b][a]).collect();
            let idom = strict.iter().copied().find(|&c| strict.iter().all(|&a| sets[c][a]));
            assert_eq!(dom.idom(block(b)).map(|x| x.index()), idom, "idom of {b} in {succs:?}");
            for &child in dom.children(block(b)) {
                assert_eq!(dom.idom(child), Some(block(b)));
            }
        }
        // Reverse postorder: a reachable block comes after its immediate dominator.
        for (position, &b) in cfg.rpo().iter().enumerate() {
            assert_eq!(cfg.rpo_index(b), Some(position as u32));
            if let Some(idom) = dom.idom(b) {
                assert!(cfg.rpo_index(idom) < cfg.rpo_index(b));
            }
        }
        assert_eq!(cfg.rpo().len(), reachable.iter().filter(|&&r| r).count());
    }
}

#[test]
fn uses_counts_users_and_edits() {
    let mut func = parsed(
        "b0:
  v0:64 = entryreg r0
  v1:64 = const 1
  v2:64 = add v0, v1
  v3:64 = add v2, v2
  v4:1 = ult v3, v0
  branch v4, b1(v2, v0), b2
b1(v5:64, v6:64):
  v7:64 = sub v5, v6
  return [r0=v7]
b2:
  return [r0=v3]
",
        "ssa",
    );
    let b0: Vec<Inst> = func.block_insts(func.entry()).collect();
    let (v0, v1, v2, v3, v4, branch) = (b0[0], b0[1], b0[2], b0[3], b0[4], b0[5]);
    let mut uses = Uses::new();
    uses.compute(&func);
    let counts = |uses: &Uses| [v0, v1, v2, v3, v4].map(|v| uses.count(v));
    // v0: add, ult, edge argument. v2: twice in v3, once on the edge.
    assert_eq!(counts(&uses), [3, 1, 3, 2, 1]);
    assert_eq!(uses.count(branch), 0);
    let mut users: Vec<Inst> = uses.users(v2).collect();
    users.sort();
    assert_eq!(users, [v3, v3, branch]);
    assert_eq!(uses.users(v4).collect::<Vec<_>>(), [branch]);
    assert_eq!(uses.users(branch).count(), 0);

    // replace_all_uses rewrites operands and edge arguments, and moves the counts.
    uses.replace_all_uses(&mut func, v2, v0);
    assert_eq!(counts(&uses), [6, 1, 0, 2, 1]);
    assert_eq!(func.args(v3), [v0, v0]);
    assert_eq!(func.edge_args(func.succ_edges(branch).next().unwrap()), [v0, v0]);
    assert_eq!(uses.users(v2).count(), 0);
    // The now dead `v2` can go; its operands lose a use each.
    uses.remove_inst(&mut func, v2);
    assert_eq!(counts(&uses), [5, 0, 0, 2, 1]);
    uses.remove_inst(&mut func, v1);
    // replace_inst: `v3 = add v0, v0` becomes `v3 = neg v0`.
    uses.replace_inst(&mut func, v3, InstData::unary(Op::Neg, Sub::NONE, Ty::I64, v0, 0));
    assert_eq!(counts(&uses), [4, 0, 0, 2, 1]);
    // A new instruction made after `compute`.
    let fresh = func.create_inst(InstData::binary(Op::Xor, Sub::NONE, Ty::I64, v3, v0, 0), SYNTHETIC);
    func.insert_before(fresh, v4);
    uses.add_uses_of(&func, fresh);
    assert_eq!((uses.count(v3), uses.count(v0), uses.count(fresh)), (3, 5, 0));
    uses.replace_all_uses(&mut func, v3, fresh);
    // `fresh` itself used v3: it now uses itself, which the verifier rejects; undo that operand.
    assert_eq!(func.args(fresh), [fresh, v0]);
    func.args_mut(fresh)[0] = v3;
    uses.remove_use(fresh);
    uses.add_use(v3, fresh);
    assert_eq!((uses.count(v3), uses.count(fresh)), (1, 2));
    assert_eq!(verify(&func), Ok(()));
    // User lists are supersets: stale entries are allowed, real users are never missing.
    let mut recomputed = Uses::new();
    recomputed.compute(&func);
    for block in func.blocks().collect::<Vec<_>>() {
        for inst in func.block_insts(block) {
            assert_eq!(uses.count(inst), recomputed.count(inst), "{inst}");
            let listed: Vec<Inst> = uses.users(inst).collect();
            assert!(recomputed.users(inst).all(|user| listed.contains(&user)), "{inst}");
        }
    }
    assert_eq!(uses.count(Inst::from_u32(9999)), 0);
    assert_eq!(uses.users(Inst::from_u32(9999)).count(), 0);
}
