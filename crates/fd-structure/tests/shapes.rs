//! One test per control-flow shape: the expected region tree in the debug text form
//! (`fd_structure::dump`), with the number of gotos. Every tree is also checked by
//! `verify_regions`, in every mode (`support::structure_spec`).

mod support;

use support::structure_spec;

/// Structures the CFG `spec` (see `support::cfg_ir`) and compares the tree with `expected`.
/// `gotos` counts what C has to print as `goto`: gotos plus multi-level breaks and continues.
#[track_caller]
fn check(spec: &str, expected: &str, gotos: u32) {
    let structured = structure_spec(spec);
    // The expected text starts on the line after the opening quote.
    let expected = expected.strip_prefix('\n').unwrap_or(expected);
    assert_eq!(structured.text, expected, "\n{}", structured.text);
    assert_eq!(structured.metrics.c_gotos(), gotos);
}

/// `if (c) { A }`.
#[test]
fn if_then() {
    check(
        "b0: S; if b1 b2\nb1: S; jump b2\nb2: ret",
        r"
if (b0) {
  b1
}
b2 return
",
        0,
    );
}

/// `if (c) { A } else { B }`.
#[test]
fn if_else() {
    check(
        "b0: if b1 b2\nb1: S; jump b3\nb2: S; jump b3\nb3: ret",
        r"
if (b0) {
  b1
} else {
  b2
}
b3 return
",
        0,
    );
}

/// `if .. else if .. else if ..`: each `else` holds the next `if`.
#[test]
fn else_if_chain() {
    check(
        "b0: if b1 b2\nb1: S; jump b6\nb2: S; if b3 b4\nb3: S; jump b6\nb4: S; if b5 b6\nb5: S; jump b6\nb6: ret",
        r"
if (b0) {
  b1
} else {
  if (b2) {
    b3
  } else {
    if (b4) {
      b5
    }
  }
}
b6 return
",
        0,
    );
}

/// Three nested `if`s (their blocks have stores, so no `&&`) that all skip to one exit.
#[test]
fn nested_ifs_shared_exit() {
    check(
        "b0: S; if b1 b4\nb1: S; if b2 b4\nb2: S; if b3 b4\nb3: S; jump b4\nb4: ret",
        r"
if (b0) {
  if (b1) {
    if (b2) {
      b3
    }
  }
}
b4 return
",
        0,
    );
}

/// `if (a && b) { A }`: the second test is a pure block reached only when the first is true.
#[test]
fn short_circuit_and() {
    check(
        "b0: if b1 b3\nb1: if b2 b3\nb2: S; jump b3\nb3: ret",
        r"
if (b0 && b1) {
  b2
}
b3 return
",
        0,
    );
}

/// `if (a || b) { A }`.
#[test]
fn short_circuit_or() {
    check(
        "b0: if b2 b1\nb1: if b2 b3\nb2: S; jump b3\nb3: ret",
        r"
if (b0 || b1) {
  b2
}
b3 return
",
        0,
    );
}

/// `if ((a && b) || (c && d)) { A } else { B }`.
#[test]
fn short_circuit_mixed() {
    check(
        "b0: if b1 b2\nb1: if b4 b2\nb2: if b3 b5\nb3: if b4 b5\nb4: S; jump b6\nb5: S; jump b6\nb6: ret",
        r"
if ((b0 && b1) || (b2 && b3)) {
  b4
} else {
  b5
}
b6 return
",
        0,
    );
}

/// `if (!(a || b)) { A }`: both tests leave to the join when true.
#[test]
fn short_circuit_negated() {
    check(
        "b0: if b3 b1\nb1: if b3 b2\nb2: S; jump b3\nb3: ret",
        r"
if (b0 || b1) {} else {
  b2
}
b3 return
",
        0,
    );
}

/// The second test has a store: it cannot be a condition operand, the `if`s stay nested.
#[test]
fn impure_operand_stays_nested() {
    check(
        "b0: if b1 b3\nb1: S; if b2 b3\nb2: S; jump b3\nb3: ret",
        r"
if (b0) {
  if (b1) {
    b2
  }
}
b3 return
",
        0,
    );
}

/// `if (a && (store, b)) { A } else { B }`: without `&&` one of the two ways into B is a goto.
/// (The code after it has seven stores: too much to copy in place of the goto.)
#[test]
fn impure_operand_with_else() {
    check(
        "b0: if b1 b3\nb1: S; if b2 b3\nb2: S; jump b4\nb3: S; jump b4\nb4: S; S; S; S; S; S; S; ret",
        r"
if (b0) {
  if (b1) {
    b2 goto b4
  }
}
b3
b4:
b4 return
",
        1,
    );
}

/// Guards that return: the code after each `if` follows it instead of nesting in an `else`.
#[test]
fn early_returns() {
    check(
        "b0: if b1 b2\nb1: ret\nb2: S; if b3 b4\nb3: ret\nb4: S; jump b5\nb5: ret",
        r"
if (b0) {
  b1 return
}
if (b2) {
  b3 return
}
b4
b5 return
",
        0,
    );
}

/// `while (c) { A }`; the body block is also the step.
#[test]
fn while_loop() {
    check(
        "b0: S; jump b1\nb1: if b2 b3\nb2: S; jump b1\nb3: ret",
        r"
b0
loop L0 while continue=b2 step=b2 {
  if (b1) {} else break L0
  b2
}
b3 return
",
        0,
    );
}

/// `while (a && b) { A }`.
#[test]
fn while_compound_condition() {
    check(
        "b0: S; jump b1\nb1: if b2 b4\nb2: if b3 b4\nb3: S; jump b1\nb4: ret",
        r"
b0
loop L0 while continue=b3 step=b3 {
  if (b1 && b2) {} else break L0
  b3
}
b4 return
",
        0,
    );
}

/// `if (b0 && !(b1 && !(b2 && ..)))`, thirty tests: every operand after the first enters
/// negated, so each `&&` adds two levels to the condition (the `&&` and the `!`). Absorbing stops
/// when the height, `!`s counted, would pass `MAX_COND_DEPTH`; the verifier rejected the tree when
/// only the operators were counted (four functions of Godot, three of node).
#[test]
fn negated_chain_within_the_condition_height() {
    use std::fmt::Write;
    let (n, t, f) = (30, 30, 31);
    let mut spec = String::new();
    for i in 0..n - 1 {
        let shared = if (n - 2 - i) % 2 == 0 { t } else { f };
        writeln!(spec, "b{i}: if b{} b{shared}", i + 1).unwrap();
    }
    writeln!(spec, "b{}: if b{t} b{f}\nb{t}: P; ret\nb{f}: P; ret", n - 1).unwrap();
    let structured = structure_spec(&spec);
    assert_eq!(structured.metrics.c_gotos(), 0, "{}", structured.text);
    // The longest condition takes as many tests as fit: 13, 12 `&&` and 11 `!(..)` on
    // the way down to a negated leaf, height 24.
    let longest = structured.text.lines().map(|line| line.matches(" && ").count()).max();
    assert_eq!(longest, Some(12), "{}", structured.text);
}

/// `do { A; B } while (c)`: the test is the tail of the body.
#[test]
fn do_while_loop() {
    check(
        "b0: S; jump b1\nb1: S; jump b2\nb2: S; if b1 b3\nb3: ret",
        r"
b0
loop L0 do-while continue=b2 {
  b1
  if (b2) {} else break L0
}
b3 return
",
        0,
    );
}

/// A `do-while` whose body jumps to the test from two places: `continue` goes to the tail.
#[test]
fn do_while_with_continue() {
    check(
        "b0: jump b1\nb1: S; if b2 b4\nb2: S; if b4 b3\nb3: S; jump b4\nb4: if b1 b5\nb5: ret",
        r"
b0
loop L0 do-while continue=b4 {
  if (b1) {} else continue L0
  if (b2) {} else {
    b3
  }
  if (b4) {} else break L0
}
b5 return
",
        0,
    );
}

/// `for (; c; step) { .. if (x) continue; .. }`: `continue` goes to the step block.
#[test]
fn for_loop_with_continue() {
    check(
        "b0: S; jump b1\nb1: if b2 b6\nb2: S; if b5 b3\nb3: S; if b5 b4\nb4: S; jump b5\nb5: S; jump b1\nb6: ret",
        r"
b0
loop L0 while continue=b5 step=b5 {
  if (b1) {} else break L0
  if (b2) continue L0
  if (b3) {} else {
    b4
  }
  b5
}
b6 return
",
        0,
    );
}

/// `while (c) { if (x) continue; if (y) break; A }` with two back edges: `continue` goes to the header.
#[test]
fn loop_break_continue() {
    check(
        "b0: jump b1\nb1: if b2 b5\nb2: S; if b1 b3\nb3: S; if b5 b4\nb4: S; jump b1\nb5: S; ret",
        r"
b0
loop L0 while {
  if (b1) {} else break L0
  if (b2) continue L0
  if (b3) break L0
  b4
}
b5 return
",
        0,
    );
}

/// An inner loop that can leave both loops at once: one jump needs a label. The outer loop's
/// test returns on the spot rather than nest the inner loop.
#[test]
fn nested_loops_two_level_break() {
    check(
        "b0: jump b1\nb1: S; if b2 b6\nb2: S; if b3 b5\nb3: S; if b6 b4\nb4: S; jump b2\nb5: S; jump b1\nb6: ret",
        r"
b0
loop L0 continue=b5 {
  if (b1) {} else {
    b6 return
  }
  loop L1 continue=b4 {
    if (b2) {} else continue L0
    if (b3) break L1
    b4
  }
  b6 return (copy)
  b5:
  b5
}
",
        1,
    );
}

/// A loop with two back edges and an exit path that runs a block before leaving.
#[test]
fn loop_two_latches() {
    check(
        "b0: jump b1\nb1: S; if b2 b5\nb2: S; if b1 b3\nb3: S; if b1 b4\nb4: S; jump b5\nb5: ret",
        r"
b0
loop L0 {
  if (b1) {} else break L0
  if (b2) continue L0
  if (b3) {} else {
    b4 break L0
  }
}
b5 return
",
        0,
    );
}

/// `for (;;) { A; B }`.
#[test]
fn infinite_loop() {
    check(
        "b0: jump b1\nb1: S; jump b2\nb2: S; jump b1",
        r"
b0
loop L0 continue=b2 {
  b1
  b2
}
",
        0,
    );
}

/// `for (;;) { A; if (c) break; B } return`: the returning block is the exit of the header's test
/// and follows the loop.
#[test]
fn infinite_loop_with_return() {
    check(
        "b0: jump b1\nb1: S; if b2 b3\nb2: S; ret\nb3: S; jump b1",
        r"
b0
loop L0 continue=b3 {
  if (b1) break L0
  b3
}
b2 return
",
        0,
    );
}

/// One block that jumps to itself: `do { A } while (c)`.
#[test]
fn self_loop() {
    check(
        "b0: jump b1\nb1: S; if b1 b2\nb2: ret",
        r"
b0
loop L0 do-while {
  if (b1) {} else break L0
}
b2 return
",
        0,
    );
}

/// One pure block that jumps to itself: `while (c) {}`.
#[test]
fn self_loop_pure() {
    check(
        "b0: S; jump b1\nb1: if b1 b2\nb2: ret",
        r"
b0
loop L0 while {
  if (b1) {} else break L0
}
b2 return
",
        0,
    );
}

/// The entry block is the loop.
#[test]
fn entry_is_loop_header() {
    check(
        "b0: S; if b0 b1\nb1: ret",
        r"
loop L0 do-while {
  if (b0) {} else break L0
}
b1 return
",
        0,
    );
}

/// A loop inside an `if` whose exits go to the join after the `if`: reached by `break` because nothing follows the loop.
#[test]
fn loop_exit_to_outer_join() {
    check(
        "b0: if b1 b4\nb1: if b2 b4\nb2: S; if b4 b3\nb3: S; jump b1\nb4: S; ret",
        r"
if (b0) {
  loop L0 while continue=b3 step=b3 {
    if (b1) {} else break L0
    if (b2) break L0
    b3
  }
}
b4 return
",
        0,
    );
}

/// A switch with four bodies and a common follow.
#[test]
fn switch_dense() {
    check(
        "b0: switch 0:b1 1:b2 2:b3 default:b4\nb1: S; jump b5\nb2: S; jump b5\nb3: S; jump b5\nb4: S; jump b5\nb5: ret",
        r"
switch b0 {
  case 0: {
    b1
  }
  case 1: {
    b2
  }
  case 2: {
    b3
  }
  default: {
    b4
  }
}
b5 return
",
        0,
    );
}

/// A switch without default body: the default edge goes to the follow.
#[test]
fn switch_default_to_follow() {
    check(
        "b0: switch 0:b1 1:b2 default:b3\nb1: S; jump b3\nb2: S; jump b3\nb3: ret",
        r"
switch b0 {
  case 0: {
    b1
  }
  case 1: {
    b2
  }
  default: {}
}
b3 return
",
        0,
    );
}

/// Several case values per body.
#[test]
fn switch_shared_targets() {
    check(
        "b0: switch 0:b1 1:b1 2:b2 3:b1 default:b3\nb1: S; jump b3\nb2: S; jump b3\nb3: ret",
        r"
switch b0 {
  case 0, 1, 3: {
    b1
  }
  case 2: {
    b2
  }
  default: {}
}
b3 return
",
        0,
    );
}

/// Case 0 falls into case 1.
#[test]
fn switch_fallthrough() {
    check(
        "b0: switch 0:b1 1:b2 2:b3 default:b4\nb1: S; jump b2\nb2: S; jump b4\nb3: S; jump b4\nb4: ret",
        r"
switch b0 {
  case 0: {
    b1
  } fallthrough
  case 1: {
    b2
  }
  case 2: {
    b3
  }
  default: {}
}
b4 return
",
        0,
    );
}

/// A chain of fallthroughs; the last link is the default case, which returns.
#[test]
fn switch_fallthrough_chain() {
    check(
        "b0: switch 0:b1 1:b2 2:b3 default:b5\nb1: S; jump b2\nb2: S; jump b3\nb3: S; jump b5\nb5: ret",
        r"
switch b0 {
  case 0: {
    b1
  } fallthrough
  case 1: {
    b2
  } fallthrough
  case 2: {
    b3
  } fallthrough
  default: {
    b4 return
  }
}
",
        0,
    );
}

/// Every case returns.
#[test]
fn switch_cases_return() {
    check(
        "b0: switch 0:b1 1:b2 default:b3\nb1: ret\nb2: ret\nb3: S; jump b4\nb4: S; ret",
        r"
switch b0 {
  case 0: {
    b1 return
  }
  case 1: {
    b2 return
  }
  default: {
    b3
    b4 return
  }
}
",
        0,
    );
}

/// `case 0: if (c) break; A; break;`.
#[test]
fn switch_case_with_break_in_if() {
    check(
        "b0: switch 0:b1 default:b4\nb1: S; if b4 b2\nb2: S; jump b4\nb4: ret",
        r"
switch b0 {
  case 0: {
    if (b1) {} else {
      b2
    }
  }
  default: {}
}
b3 return
",
        0,
    );
}

/// A switch in a loop: one case repeats the loop, one falls into the default case, which may leave through the returning case.
#[test]
fn switch_in_loop() {
    check(
        "b0: jump b1\nb1: S; switch 0:b2 1:b3 2:b6 default:b4\nb2: S; jump b1\nb3: S; jump b4\nb4: S; if b1 b5\nb5: S; jump b6\nb6: ret",
        r"
b0
loop L0 {
  switch b1 {
    case 0: {
      b2
    }
    case 1: {
      b3
    } fallthrough
    default: {
      if (b4) break switch(b1)
      b5
    } fallthrough
    case 2: {
      b6 return
    }
  }
}
",
        0,
    );
}

/// `while (c) { switch (x) { case 0: A; continue; case 1: B; } C }`.
#[test]
fn switch_in_loop_continue_and_break() {
    check(
        "b0: jump b1\nb1: if b2 b6\nb2: S; switch 0:b3 1:b4 default:b5\nb3: S; jump b1\nb4: S; jump b5\nb5: S; jump b1\nb6: ret",
        r"
b0
loop L0 while {
  if (b1) {} else break L0
  switch b2 {
    case 0: {
      b3 continue L0
    }
    case 1: {
      b4
    }
    default: {}
  }
  b5
}
b6 return
",
        0,
    );
}

/// A loop as a case body.
#[test]
fn loop_in_switch_case() {
    check(
        "b0: switch 0:b1 default:b4\nb1: if b2 b3\nb2: S; jump b1\nb3: S; jump b4\nb4: ret",
        r"
switch b0 {
  case 0: {
    loop L0 while continue=b2 step=b2 {
      if (b1) {} else break L0
      b2
    }
    b3
  } fallthrough
  default: {
    b4 return
  }
}
",
        0,
    );
}

/// A cycle with two entries: no loop is formed, the retreating edge is a goto (into the arm
/// that holds the other entry).
#[test]
fn irreducible_two_entries() {
    check(
        "b0: if b1 b2\nb1: S; jump b2\nb2: S; if b1 b3\nb3: ret",
        r"
if (b0) {
  b1:
  b1
}
if (b2) goto b1
b3 return
",
        1,
    );
}

/// A two-entry cycle inside a proper loop.
#[test]
fn irreducible_in_loop() {
    check(
        "b0: jump b1\nb1: S; if b2 b3\nb2: S; jump b3\nb3: S; if b2 b4\nb4: S; if b1 b5\nb5: ret",
        r"
b0
loop L0 do-while continue=b4 {
  if (b1) {
    b2:
    b2
  }
  if (b3) goto b2
  if (b4) {} else break L0
}
b5 return
",
        1,
    );
}

/// Blocks the entry does not reach are listed apart, flat.
#[test]
fn unreachable_blocks() {
    check(
        "b0: ret\nb1: S; jump b2\nb2: if b1 b0\nb3: switch 0:b1 default:b3",
        r"
b0:
b0 return
unreachable:
b1:
b1
if (b2) goto b1 else goto b0
b3:
switch b3 {
  case 0: goto b1
  default: goto b3
}
",
        4,
    );
}

/// Two guards jumping to a shared failure tail: the first returns on the spot (a copy of the
/// tail), so the rest does not nest in it; the second nests what is too small to bother.
#[test]
fn goto_fail_tail() {
    check(
        "b0: S; if b5 b1\nb1: S; if b5 b2\nb2: S; if b3 b4\nb3: S; jump b4\nb4: S; ret\nb5: P; ret",
        r"
if (b0) {
  b5 return
}
if (b1) {} else {
  if (b2) {
    b3
  }
  b4 return
}
b5 return (copy)
",
        0,
    );
}

/// Blocks ending in a trap, `unreachable`, an unresolved indirect jump and a tail call.
#[test]
fn terminal_kinds() {
    check(
        "b0: switch 0:b1 1:b2 2:b3 default:b4\nb1: trap\nb2: unreachable\nb3: ijump\nb4: tailcall",
        r"
switch b0 {
  case 0: {
    b1 trap
  }
  case 1: {
    b2 unreachable
  }
  case 2: {
    b3 ijump
  }
  default: {
    b4 tailcall
  }
}
",
        0,
    );
}

/// Straight-line blocks.
#[test]
fn jump_chain() {
    check(
        "b0: S; jump b1\nb1: S; jump b2\nb2: ret",
        r"
b0
b1
b2 return
",
        0,
    );
}

/// A branch whose edges go to the same block.
#[test]
fn branch_both_edges_same_target() {
    check(
        "b0: S; if b1 b1\nb1: ret",
        r"
if (b0) {}
b1 return
",
        0,
    );
}
