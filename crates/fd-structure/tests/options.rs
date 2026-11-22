//! Block arguments, the options of `structure_with`, the metrics and the stress shapes.

mod support;

use fd_structure::{LoopForm, Metrics, Node, Options, Transfer};
use support::generate::{big_switch, if_chain, irreducible_ladder, nested_ifs, nested_loops};
use support::{cfg_ir, parse, structure_all_modes, structure_checked, structure_spec};

/// `if (a && b) { A }` in the text IR, the two edges into the join carrying `args`.
fn and_with_args(first: &str, second: &str) -> String {
    format!(
        "func @0x1000 isa=test form=ssa {{
         b0:
           v0:64 = entryreg r1
           v1:64 = const 7
           v2:1 = eq v0, v1
           branch v2, b1, b3({first})
         b1:
           v3:1 = ult v0, v1
           branch v3, b2, b3({second})
         b2:
           store v0, v0
           jump b3(v0)
         b3(v4:64):
           return []
         }}"
    )
}

/// The edges of a short-circuit condition into one target share a transfer, so they must
/// copy the same values.
#[test]
fn short_circuit_needs_equal_block_arguments() {
    let same = structure_all_modes(&parse(&and_with_args("v1", "v1")));
    assert_eq!(same.text, "if (b0 && b1) {\n  b2\n}\nb3 return\n");
    let different = structure_all_modes(&parse(&and_with_args("v1", "v0")));
    assert_eq!(different.text, "if (b0) {\n  if (b1) {\n    b2\n  }\n}\nb3 return\n");
    assert_eq!(different.metrics.short_circuit_conditions, 0);
}

/// A condition operand takes no parameters: its entry edge is inside the condition, where no
/// copy can be printed.
#[test]
fn operand_with_parameter_is_not_merged() {
    let func = parse(
        "func @0x1000 isa=test form=ssa {
         b0:
           v0:64 = entryreg r1
           v1:1 = eq v0, v0
           branch v1, b1(v0), b3
         b1(v2:64):
           v3:1 = ult v2, v0
           branch v3, b2, b3
         b2:
           store v0, v0
           jump b3
         b3:
           return []
         }",
    );
    assert_eq!(structure_all_modes(&func).metrics.short_circuit_conditions, 0);
}

/// Falling into a case would run the copies of that case's own edges: a case target with
/// parameters is reached by a jump instead.
#[test]
fn case_with_parameters_is_not_fallen_into() {
    let function = |param: &str, arg: &str| {
        parse(&format!(
            "func @0x1000 isa=test form=ssa {{
             b0:
               v0:64 = entryreg r1
               switch v0, 0 => b1, 1 => b2{arg}, 2 => b3, default => b4
             b1:
               store v0, v0
               jump b2{arg}
             b2{param}:
               store v0, v0
               jump b4
             b3:
               store v0, v0
               jump b4
             b4:
               return []
             }}"
        ))
    };
    let plain = structure_all_modes(&function("", ""));
    assert_eq!(plain.metrics.case_fallthroughs, 1);
    assert_eq!(plain.metrics.c_gotos(), 0);
    let with_param = structure_all_modes(&function("(v9:64)", "(v0)"));
    assert_eq!(with_param.metrics.case_fallthroughs, 0);
}

#[test]
fn flat_fallback_lists_blocks_with_gotos() {
    let func = cfg_ir("b0: S; jump b1\nb1: if b2 b3\nb2: S; jump b1\nb3: ret");
    let flat = structure_checked(&func, &Options { max_blocks: 3, ..Options::DEFAULT });
    assert!(flat.regions.is_flat());
    // Reverse postorder: the exit block comes before the body block.
    assert_eq!(flat.text, "b0\nb1:\nif (b1) goto b2\nb3 return\nb2:\nb2 goto b1\n");
    assert_eq!((flat.metrics.gotos, flat.metrics.labels, flat.metrics.loops()), (2, 2, 0));
    // At the limit the function is structured.
    let structured = structure_checked(&func, &Options { max_blocks: 4, ..Options::DEFAULT });
    assert!(!structured.regions.is_flat());
    assert_eq!(structured.metrics.gotos, 0);
}

#[test]
fn depth_limit_moves_bodies_out() {
    let func = cfg_ir("b0: S; if b1 b4\nb1: S; if b2 b4\nb2: S; if b3 b4\nb3: S; jump b4\nb4: ret");
    let full = structure_checked(&func, &Options::DEFAULT);
    assert_eq!(full.metrics.max_depth, 3);
    let shallow = structure_checked(&func, &Options { max_depth: 1, ..Options::DEFAULT });
    // The body of the second `if` does not fit: it ends the function, entered by a goto, with
    // its own copy of the return.
    assert_eq!(
        shallow.text,
        "if (b0) {\n  if (b1) goto b2\n}\nb4 return\nb2:\nif (b2) {\n  b3\n}\nb4 return (copy)\n"
    );
    assert_eq!(shallow.metrics.max_depth, 1);
    // No nesting at all: no loop is formed either.
    let looping = cfg_ir("b0: S; jump b1\nb1: if b2 b3\nb2: S; jump b1\nb3: ret");
    let none = structure_checked(&looping, &Options { max_depth: 0, ..Options::DEFAULT });
    assert_eq!((none.metrics.loops(), none.metrics.max_depth), (0, 0));
}

#[test]
fn short_circuit_can_be_turned_off() {
    let func = cfg_ir("b0: if b1 b3\nb1: if b2 b3\nb2: S; jump b3\nb3: ret");
    let off = structure_checked(&func, &Options { short_circuit: false, ..Options::DEFAULT });
    assert_eq!(off.text, "if (b0) {\n  if (b1) {\n    b2\n  }\n}\nb3 return\n");
}

#[test]
fn metrics_count_every_construct() {
    // A `for` loop with a `continue`, a switch with a fallthrough, a short-circuit `if` and an
    // unreachable block.
    let s = structure_spec(
        "b0: S; jump b1\n\
         b1: if b2 b9\n\
         b2: S; if b8 b3\n\
         b3: S; switch 0:b4 1:b5 default:b6\n\
         b4: S; jump b5\n\
         b5: S; jump b6\n\
         b6: if b7 b8\n\
         b7: if b10 b8\n\
         b8: S; jump b1\n\
         b9: ret\n\
         b10: S; jump b8\n\
         b11: S; jump b9",
    );
    let expected = Metrics {
        blocks: 12,
        unreachable_blocks: 1,
        nodes: 12,
        ifs: 3,
        switches: 1,
        cases: 3,
        case_fallthroughs: 1,
        loops_while: 1,
        loops_with_step: 1,
        short_circuit_conditions: 1,
        condition_operators: 1,
        gotos: 1,
        labels: 1,
        breaks: 1,
        continues: 1,
        max_depth: 2,
        ..Metrics::default()
    };
    assert_eq!(s.metrics, expected, "{}", s.text);
    assert_eq!(s.metrics.c_gotos(), 1);
    assert_eq!(s.metrics.loops(), 1);
    let mut sum = s.metrics;
    sum.add(&s.metrics);
    assert_eq!((sum.blocks, sum.gotos, sum.max_depth), (24, 2, 2));
}

/// The accessors an emitter uses, on a `while` loop.
#[test]
fn tree_accessors() {
    let func = cfg_ir("b0: S; jump b1\nb1: if b2 b3\nb2: S; jump b1\nb3: ret");
    let s = structure_checked(&func, &Options::DEFAULT);
    let r = &s.regions;
    let top: Vec<Node> = r.body(r.root()).map(|node| r.node(node)).collect();
    let block = |index| fd_ir::Block::from_u32(index);
    let Node::Loop { index, body } = top[1] else { panic!("{top:?}") };
    assert_eq!(top[0], Node::Block { block: block(0) });
    assert_eq!(top[2], Node::Block { block: block(3) });
    let info = r.loops()[index as usize];
    assert_eq!(
        (info.header, info.form, info.continue_target, info.step),
        (block(1), LoopForm::While, block(2), block(2))
    );
    assert_eq!(r.loop_info(info.node), Some(&info));
    assert_eq!(r.entry_block(info.node), block(1));
    assert_eq!(r.node_of(block(2)), r.body(body).nth(1));
    assert!(r.unreachable_root().is_none() && !r.is_flat());
    // The header's exit is a break of the loop, its other edge and the back edge fall through.
    let transfers: Vec<Transfer> =
        func.blocks().flat_map(|b| func.block_succs(b)).map(|e| r.transfer(e)).collect();
    assert_eq!(transfers, [Transfer::Next, Transfer::Next, Transfer::Break(info.node), Transfer::Next]);
    assert!(func.blocks().all(|b| !r.has_label(b)));
}

#[test]
fn stress_shapes() {
    let ifs = structure_all_modes(&if_chain(2000).to_function());
    assert_eq!((ifs.metrics.ifs, ifs.metrics.c_gotos(), ifs.metrics.max_depth), (2000, 0, 1));

    let switch = structure_all_modes(&big_switch(3000).to_function());
    assert_eq!((switch.metrics.switches, switch.metrics.c_gotos(), switch.metrics.max_depth), (1, 0, 1));
    assert!(switch.metrics.case_fallthroughs > 700, "{:?}", switch.metrics);

    // Within the depth limit nested constructs need no goto; beyond it they still verify. (The
    // nested `if`s share their exit, a return: without copies of it they nest as deep as the
    // graph, with them each returns on the spot.)
    let limit = Options::DEFAULT.max_depth as usize;
    let no_copies = Options { tail_copies: false, ..Options::DEFAULT };
    let loops = structure_checked(&nested_loops(limit).to_function(), &Options::DEFAULT);
    assert_eq!((loops.metrics.loops() as usize, loops.metrics.c_gotos()), (limit, 0), "{:?}", loops.metrics);
    let nested = structure_checked(&nested_ifs(limit - 1).to_function(), &no_copies);
    assert_eq!(nested.metrics.c_gotos(), 0);
    for (graph, options) in [(nested_loops(1000), Options::DEFAULT), (nested_ifs(1000), no_copies)] {
        let deep = structure_checked(&graph.to_function(), &options);
        assert_eq!(deep.metrics.max_depth, Options::DEFAULT.max_depth);
    }
    let guards = structure_checked(&nested_ifs(1000).to_function(), &Options::DEFAULT);
    assert_eq!((guards.metrics.c_gotos(), guards.metrics.max_depth), (0, 3), "{:?}", guards.metrics);

    let ladder = structure_all_modes(&irreducible_ladder(500).to_function());
    assert_eq!(ladder.metrics.loops(), 0);
    assert!(ladder.metrics.gotos >= 500);
}

/// Functions the IR verifier would reject still structure without panicking: no blocks at all,
/// and a block without terminator (it is a block with no successor).
#[test]
fn malformed_functions_do_not_panic() {
    use fd_ir::{Cfg, DomTree, Function, test_isa::ISA};
    use fd_structure::{Regions, StructureScratch, dump, structure, verify_regions};
    let empty = Function::new(&ISA);
    let open =
        fd_ir::parse("func @0x0 isa=test form=ssa {\nb0:\n  v0:64 = const 1\nb1:\n  jump b0\n}\n", &ISA)
            .unwrap();
    for func in [&empty, &open] {
        let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
        cfg.compute(func);
        dom.compute(func, &cfg);
        let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());
        structure(func, &cfg, &dom, &mut regions, &mut scratch);
        assert_eq!(verify_regions(func, &cfg, &regions), Ok(()));
        let _ = dump(func, &regions);
    }
}
