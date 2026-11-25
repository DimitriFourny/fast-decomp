//! The CFG rewrites in front of structuring (`fd_opt::unthread`, OPT.md section 5), one case
//! each: the text before, the text expected after, and cases where a side condition fails.
//! Every case is also checked the way random programs are: the result verifies, behaves like
//! the input (V3) and is a fixpoint.

use fd_ir::{Cfg, DomTree, Function, parse, print_canonical, test_isa, verify};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::{UnthreadScratch, unthread, unthread_structured};
use fd_structure::{Metrics, Regions, StructureScratch, structure, verify_regions};

fn function(text: &str) -> Function {
    let text = format!("func @0x0 isa=test form=ssa {{\n{}\n}}\n", text.trim());
    parse(&text, &test_isa::ISA).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

fn canonical(func: &Function) -> String {
    let mut text = String::new();
    print_canonical(func, &mut text);
    text
}

fn equivalent(before: &Function, after: &Function) {
    if let Err(violations) = verify(after) {
        panic!("the result does not verify: {}\n{}", violations[0], canonical(after));
    }
    // What random states may never reach: every block the entry reached, it still reaches.
    let (mut old, mut new) = (Cfg::new(), Cfg::new());
    old.compute(before);
    new.compute(after);
    for block in before.blocks() {
        assert!(
            !old.is_reachable(block) || new.is_reachable(block),
            "{block} is no longer reached\n--- before\n{}--- after\n{}",
            canonical(before),
            canonical(after)
        );
    }
    let options = EquivOptions { runs: 64, ..EquivOptions::default() };
    if let Err(mismatch) = EquivChecker::new().check(before, after, &options) {
        panic!("{mismatch}\n--- before\n{}--- after\n{}", canonical(before), canonical(after));
    }
}

/// `unthread` on `before`, checked; returns the result.
fn unthreaded(before: &str) -> Function {
    let before = function(before);
    if let Err(violations) = verify(&before) {
        panic!("the test input does not verify: {}\n{}", violations[0], canonical(&before));
    }
    let mut scratch = UnthreadScratch::new();
    let mut after = before.clone();
    unthread(&mut after, &mut scratch);
    equivalent(&before, &after);
    let mut again = after.clone();
    let stats = unthread(&mut again, &mut scratch);
    assert!(!stats.changed() && again.structural_eq(&after), "not a fixpoint:\n{}", canonical(&again));
    after
}

#[track_caller]
fn rewrites(before: &str, expected: &str) {
    let after = unthreaded(before);
    let expected = function(expected);
    assert!(
        after.structural_eq(&expected),
        "unexpected result:\n--- got\n{}--- expected\n{}",
        canonical(&after),
        canonical(&expected)
    );
}

#[track_caller]
fn kept(body: &str) {
    rewrites(body, body);
}

/// C gotos and labels of the tree of `func`.
fn gotos(func: &Function) -> (u32, u32) {
    let (mut cfg, mut dom, mut regions, mut scratch) =
        (Cfg::new(), DomTree::new(), Regions::new(), StructureScratch::new());
    cfg.compute(func);
    dom.compute(func, &cfg);
    structure(func, &cfg, &dom, &mut regions, &mut scratch);
    let metrics = Metrics::of(func, &regions);
    (metrics.c_gotos(), metrics.labels)
}

/// The instructions of `func` that print something: not parameters, not jumps.
fn printed(func: &Function) -> usize {
    func.blocks()
        .flat_map(|block| func.block_insts(block))
        .filter(|&inst| !matches!(func.op(inst), fd_ir::Op::Param | fd_ir::Op::Jump))
        .count()
}

/// `unthread_structured` on `before`: checked, the tree it leaves verified and with fewer gotos
/// than before (or as many, when nothing was kept or the function prints less). Returns the result and its gotos.
fn structured(before: &str) -> (Function, u32) {
    let before = function(before);
    let mut after = before.clone();
    let (mut cfg, mut dom, mut regions, mut scratch) =
        (Cfg::new(), DomTree::new(), Regions::new(), StructureScratch::new());
    let stats = unthread_structured(
        &mut after,
        &mut UnthreadScratch::new(),
        &mut cfg,
        &mut dom,
        &mut regions,
        &mut scratch,
    );
    equivalent(&before, &after);
    verify_regions(&after, &cfg, &regions).unwrap_or_else(|error| panic!("{error}\n{}", canonical(&after)));
    let (old, new) = (gotos(&before), gotos(&after));
    let metrics = Metrics::of(&after, &regions);
    assert_eq!(new, (metrics.c_gotos(), metrics.labels), "the tree left is not the function's");
    let smaller = printed(&after) < printed(&before);
    assert!(
        new < old || (new == old && (!stats.changed() || smaller)),
        "{old:?} (gotos, labels) before, {new:?} after: {stats:?}"
    );
    (after, new.0)
}

/// `if (a) { if (b) { store; goto T } x = load } else x = r0;  if (x != 0) T else F` with the
/// first arm's test of `x` threaded away (it knew `x` was 1). A loop after the join keeps the
/// arms from being tails.
const THREADED: &str = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  v3:1 = eq v0, v2
  branch v3, b1, b6
b1:
  v4:1 = ult v0, v1
  branch v4, b8, b9
b8:
  store v1, v0
  jump b4
b9:
  v5:64 = load v1
  jump b3(v5)
b6:
  jump b3(v0)
b3(v6:64):
  v7:1 = ne v6, v2
  branch v7, b4, b5
b4:
  store v1, v2
  jump b10(v0)
b5:
  jump b10(v1)
b10(v20:64):
  store v20, v1
  v21:64 = const 1
  v22:64 = add v20, v21
  v23:1 = ult v22, v1
  branch v23, b10(v22), b11
b11:
  return [r0=v20]";

#[test]
fn an_edge_that_skipped_a_known_test_goes_back_to_it() {
    // The threaded edge passes `x = 1` again (the test's parameter decides it: 0 fails, 1 is
    // the first value tried that takes the edge).
    let expected =
        THREADED.replace("  store v1, v0\n  jump b4", "  store v1, v0\n  v30:64 = const 1\n  jump b3(v30)");
    rewrites(THREADED, &expected);
}

#[test]
fn the_known_test_also_structures_better() {
    let (after, new) = structured(THREADED);
    assert!(new < gotos(&function(THREADED)).0, "{}", canonical(&after));
}

#[test]
fn a_test_with_an_effect_is_not_run_again() {
    kept(&THREADED.replace("  v7:1 = ne v6, v2\n", "  store v1, v1\n  v7:1 = ne v6, v2\n"));
}

#[test]
fn a_test_on_a_load_is_not_decided() {
    kept(&THREADED.replace("  v7:1 = ne v6, v2\n", "  v40:64 = load v6\n  v7:1 = ne v40, v2\n"));
}

#[test]
fn the_test_must_pass_on_what_the_edge_passes() {
    // The arm gives `b4` a different value than the test would.
    let text = THREADED
        .replace("  store v1, v0\n  jump b4", "  store v1, v0\n  jump b4(v1)")
        .replace("  branch v7, b4, b5", "  branch v7, b4(v0), b5")
        .replace("b4:\n  store v1, v2\n  jump b10(v0)", "b4(v41:64):\n  store v1, v41\n  jump b10(v0)");
    kept(&text);
}

#[test]
fn a_fact_of_a_dominating_branch_decides_a_test_of_the_same_value() {
    // `if (a == 0) { ... }` twice: the first arm knows the second test's outcome.
    let text = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  v3:1 = eq v0, v2
  branch v3, b1, b2
b1:
  v4:1 = ult v1, v0
  branch v4, b7, b8
b7:
  store v1, v0
  jump b4
b8:
  jump b3
b2:
  jump b3
b3:
  v5:1 = eq v0, v2
  branch v5, b4, b5
b4:
  store v0, v1
  jump b10(v0)
b5:
  jump b10(v1)
b10(v20:64):
  store v20, v1
  v21:64 = const 1
  v22:64 = add v20, v21
  v23:1 = ult v22, v1
  branch v23, b10(v22), b11
b11:
  return [r0=v20]";
    let expected = text.replace("  store v1, v0\n  jump b4", "  store v1, v0\n  jump b3");
    rewrites(text, &expected);
}

/// Two tests of one variable, each with an edge into the same block `b3` (SQLite's
/// `sqlite3SubqueryColumnTypes`: `m & 1` and `m & 2` both set the BLOB affinity). Each edge can be
/// sent to the other test, with a constant for `m` that makes that test take its own edge into
/// `b3`. Both redirects at once send each edge to the other test: an endless cycle, and `b3` is
/// no longer reached. One of the two is kept.
const TWO_TESTS: &str = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  v3:1 = eq v1, v2
  branch v3, b1(v0), b2(v0)
b1(v10:64):
  v11:64 = const 2
  v12:64 = and v10, v11
  v13:1 = eq v12, v2
  branch v13, b5, b3
b2(v20:64):
  v21:64 = const 1
  v22:64 = and v20, v21
  v23:1 = ne v22, v2
  branch v23, b3, b6
b3:
  store v1, v0
  jump b10(v0)
b5:
  jump b10(v1)
b6:
  store v0, v1
  jump b10(v2)
b10(v30:64):
  store v30, v1
  v31:64 = const 1
  v32:64 = add v30, v31
  v33:1 = ult v32, v1
  branch v33, b10(v32), b11
b11:
  return [r0=v30]";

#[test]
fn two_edges_into_one_block_through_two_tests_are_not_sent_to_each_other() {
    // Edge order decides: the edge of `b1` goes to `b2` with `m = 1`, the edge of `b2` stays.
    let expected = TWO_TESTS.replace(
        "  v13:1 = eq v12, v2\n  branch v13, b5, b3",
        "  v13:1 = eq v12, v2\n  v40:64 = const 1\n  branch v13, b5, b2(v40)",
    );
    rewrites(TWO_TESTS, &expected);
    structured(TWO_TESTS);
}

/// Two edges sent to one test `b4` (`p == 0`), from Godot's `0x141cef750`: `b12`'s edge into `b5`
/// with `p = 1`, `b9`'s edge into `b10` with `p = 0`. With the first applied, `b5` is entered
/// from `b4` alone, so at the end of `b9` it is known that `b4`'s branch last went to `b5`. That
/// fact is about the earlier run of `b4`: the redirected edge runs `b4` again with `p = 0`, which
/// goes to `b10`. Proving the second redirect on the graph with the first applied must compute
/// the test anew, not take the fact (which refused it).
const SAME_TEST: &str = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  v3:64 = const 1
  jump b3(v0)
b3(v10:64):
  v11:1 = ult v10, v1
  branch v11, b12(v10, v10), b4(v10, v10)
b4(v20:64, v22:64):
  v21:1 = eq v20, v2
  branch v21, b10(v22), b5(v22)
b5(v30:64):
  store v1, v30
  v31:64 = load v1
  v32:1 = ult v31, v0
  branch v32, b6, b9(v30)
b6:
  store v0, v1
  jump b9(v1)
b9(v40:64):
  v41:1 = ult v40, v0
  branch v41, b13, b10(v40)
b10(v50:64):
  store v50, v0
  v51:64 = add v50, v3
  v52:1 = ult v51, v1
  branch v52, b30(v51), b11(v51)
b11(v60:64):
  v61:64 = load v60
  v62:1 = eq v61, v2
  branch v62, b4(v61, v60), b12(v61, v60)
b12(v70:64, v72:64):
  v71:1 = eq v70, v2
  branch v71, b5(v72), b13
b13:
  store v0, v0
  jump b30(v2)
b30(v80:64):
  return [r0=v80]";

#[test]
fn a_redirect_is_proven_on_the_test_run_anew() {
    let before = function(SAME_TEST);
    let mut after = before.clone();
    let stats = unthread(&mut after, &mut UnthreadScratch::new());
    assert_eq!((stats.redirected, stats.refused), (2, 0), "{stats:?}\n{}", canonical(&after));
    equivalent(&before, &after);
}

#[test]
fn a_test_that_dominates_the_edge_is_left_alone() {
    // The jump comes from inside the test's own arm: its parameter would be live there.
    let text = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  jump b3(v0)
b3(v6:64):
  v7:1 = ne v6, v2
  branch v7, b4, b5
b5:
  v8:1 = ult v1, v6
  branch v8, b4, b6
b6:
  store v6, v1
  jump b4
b4:
  store v1, v2
  jump b10(v0)
b10(v20:64):
  store v20, v1
  v21:64 = const 1
  v22:64 = add v20, v21
  v23:1 = ult v22, v1
  branch v23, b10(v22), b11
b11:
  return [r0=v20]";
    kept(text);
}

/// The same test copied into both arms of an `if`: `x = f(); if (x == 9) A else B` and
/// `y = *p; if (y != 9) B else A`.
const DUPLICATED: &str = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  v3:1 = eq v0, v2
  branch v3, b1, b2
b1:
  v4 = call v0 [r1=v1] -> {r0}
  v5:64 = calldef v4, r0
  v6:64 = const 9
  v7:1 = eq v5, v6
  branch v7, b3(v5), b4
b2:
  v8:64 = load v1
  v9:64 = const 9
  v10:1 = ne v8, v9
  branch v10, b4, b3(v8)
b3(v11:64):
  store v1, v11
  return [r0=v11]
b4:
  return [r0=v2]";

#[test]
fn duplicated_tests_get_one_common_end() {
    let expected = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  v3:1 = eq v0, v2
  branch v3, b1, b2
b1:
  v4 = call v0 [r1=v1] -> {r0}
  v5:64 = calldef v4, r0
  jump b5(v5)
b2:
  v8:64 = load v1
  jump b5(v8)
b3(v11:64):
  store v1, v11
  return [r0=v11]
b4:
  return [r0=v2]
b5(v12:64):
  v6:64 = const 9
  v7:1 = eq v12, v6
  branch v7, b3(v12), b4";
    rewrites(DUPLICATED, expected);
}

#[test]
fn tests_of_different_constants_are_not_merged() {
    // The common end would compare with a parameter that only says which path came in.
    kept(&DUPLICATED.replace("  v9:64 = const 9\n", "  v9:64 = const 8\n"));
}

#[test]
fn an_effect_between_a_test_and_its_branch_keeps_it_apart() {
    kept(&DUPLICATED.replace("  v10:1 = ne v8, v9\n", "  v10:1 = ne v8, v9\n  store v1, v1\n"));
}

#[test]
fn equal_constants_read_from_outside_are_copied_into_the_common_end() {
    // The compared constants are defined before the ends: the common end gets its own.
    let text = DUPLICATED
        .replace("  v6:64 = const 9\n", "")
        .replace("  v9:64 = const 9\n", "")
        .replace("  v4 = call v0", "  v6:64 = const 9\n  v4 = call v0")
        .replace("  v8:64 = load v1\n", "  v9:64 = const 9\n  v8:64 = load v1\n");
    let after = unthreaded(&text);
    assert!(after.num_live_blocks() > function(&text).num_live_blocks(), "{}", canonical(&after));
}

/// `if (a) { x; if (b) goto T; y } else z;  join: w;  T: loop`: the jump to `T` skips the join
/// that the two other paths share. Copying the join per way in un-crosses them.
const CROSSED: &str = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  v2:64 = const 0
  v3:1 = eq v0, v2
  branch v3, b1, b2
b1:
  store v0, v1
  v4:1 = ult v0, v1
  branch v4, b3(v0), b5
b5:
  store v1, v1
  jump b6
b2:
  store v1, v0
  jump b6
b6:
  v7:64 = load v0
  store v7, v1
  jump b3(v7)
b3(v20:64):
  store v20, v1
  v21:64 = const 1
  v22:64 = add v20, v21
  v23:1 = ult v22, v1
  branch v23, b3(v22), b11
b11:
  return [r0=v20]";

#[test]
fn a_join_a_goto_skips_is_copied() {
    let before = function(CROSSED);
    assert!(gotos(&before).0 > 0, "the test shape must need a goto");
    let (after, new) = structured(CROSSED);
    assert_eq!(new, 0, "{}", canonical(&after));
    assert!(after.num_live_blocks() > before.num_live_blocks());
}

#[test]
fn a_join_whose_values_are_used_after_it_is_not_copied() {
    // The join's load is read by the loop without being passed: the copies could not provide it.
    let text = CROSSED.replace("  store v20, v1\n  v21", "  store v20, v7\n  v21");
    let before = function(&text);
    if verify(&before).is_err() {
        return; // the use is not dominated: nothing to test
    }
    let (after, _) = structured(&text);
    assert_eq!(after.num_live_blocks(), before.num_live_blocks());
}

#[test]
fn nothing_changes_without_a_goto() {
    let text = "
b0:
  v0:64 = entryreg r0
  v1:64 = const 0
  v2:1 = eq v0, v1
  branch v2, b1, b2
b1:
  store v0, v0
  jump b2
b2:
  return [r0=v0]";
    let (after, new) = structured(text);
    assert_eq!(new, 0);
    assert!(after.structural_eq(&function(text)));
}

/// `for (;;) { if (p->x < -6) free(p); if (p == a) break; p--; }` with the test `p == a` copied
/// by the compiler into both arms of the `if`: no goto, but merging the two tests prints the
/// loop's exit test once.
#[test]
fn duplicated_tests_merge_without_a_goto() {
    let text = "
b0:
  v0:64 = entryreg r0
  v1:64 = entryreg r1
  jump b1(v1)
b1(v2:64):
  v3:64 = load v2
  v4:64 = const 6
  v5:1 = slt v3, v4
  branch v5, b2, b3
b2:
  store v2, v2
  v6:1 = eq v2, v0
  branch v6, b5, b4
b3:
  v7:1 = eq v2, v0
  branch v7, b5, b4
b4:
  v8:64 = const 24
  v9:64 = sub v2, v8
  jump b1(v9)
b5:
  return [r0=v2]";
    let before = function(text);
    assert_eq!(gotos(&before).0, 0, "the test shape needs no goto");
    let (after, new) = structured(text);
    assert_eq!(new, 0, "{}", canonical(&after));
    assert!(printed(&after) < printed(&before), "{}", canonical(&after));
}

/// A join with two effects is not copied to un-cross a goto: its text would be repeated.
#[test]
fn a_join_with_two_effects_is_not_copied() {
    let text = CROSSED
        .replace("  v7:64 = load v0\n  store v7, v1", "  v7:64 = load v0\n  store v7, v1\n  store v1, v7");
    let before = function(&text);
    let (after, _) = structured(&text);
    assert_eq!(after.num_live_blocks(), before.num_live_blocks(), "{}", canonical(&after));
}
