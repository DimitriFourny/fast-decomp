//! Copies of small exit blocks (`Regions::is_copy`): where a block that ends the function is
//! entered from a place that cannot fall into it, that place gets its own copy instead of a
//! `goto`. Every tree is checked by `verify_regions`, in every mode.

mod support;

use fd_structure::{Metrics, Options};
use support::generate::{ProgramOptions, Rng, random_graph, random_program};
use support::{cfg_ir, structure_all_modes, structure_checked, structure_spec};

const NO_COPIES: Options = Options { tail_copies: false, ..Options::DEFAULT };

#[track_caller]
fn check(spec: &str, expected: &str, gotos: u32, copies: u32) {
    let structured = structure_spec(spec);
    let expected = expected.strip_prefix('\n').unwrap_or(expected);
    assert_eq!(structured.text, expected, "\n{}", structured.text);
    assert_eq!((structured.metrics.c_gotos(), structured.metrics.copies), (gotos, copies));
}

/// Early exits from both arms of an `if` to a return that the code after the `if` also
/// reaches: without copies two gotos, with them each exit returns on the spot.
#[test]
fn early_exits_from_two_arms() {
    let spec = "b0: S; if b1 b3\nb1: S; if b6 b2\nb2: S; jump b5\nb3: S; if b6 b4\nb4: S; jump b5\n\
                b5: S; if b6 b7\nb6: ret\nb7: S; ret";
    let without = structure_checked(&cfg_ir(spec), &NO_COPIES);
    assert_eq!(without.metrics.c_gotos(), 2, "{}", without.text);
    check(
        spec,
        r"
if (b0) {
  if (b1) {
    b6 return
  }
  b2
} else {
  if (b3) {
    b6 return (copy)
  }
  b4
}
if (b5) {
  b6 return (copy)
}
b7 return
",
        0,
        2,
    );
}

/// A return that every path reaches at the end of the function is not copied: the arms of
/// the `if` fall into it.
#[test]
fn a_join_at_the_end_is_not_copied() {
    check(
        "b0: S; if b1 b2\nb1: S; jump b3\nb2: S; jump b3\nb3: S; ret",
        r"
if (b0) {
  b1
} else {
  b2
}
b3 return
",
        0,
        0,
    );
}

/// A loop that leaves to one return from its test and from its body: the return follows the
/// loop and both exits are `break`s, nothing is copied.
#[test]
fn a_loop_exit_is_a_break_rather_than_a_copy() {
    check(
        "b0: jump b1\nb1: if b2 b4\nb2: S; if b4 b3\nb3: S; jump b1\nb4: S; ret",
        r"
b0
loop L0 while continue=b3 step=b3 {
  if (b1) {} else break L0
  if (b2) break L0
  b3
}
b4 return
",
        0,
        0,
    );
}

/// A return reached from two tests inside a loop: it is the join of their arms, inside the
/// loop, and the way on to the loop's tail is a `continue`. Nothing is copied.
#[test]
fn a_return_inside_a_loop() {
    check(
        "b0: jump b1\nb1: S; if b2 b5\nb2: S; if b6 b3\nb3: S; if b6 b4\nb4: S; jump b1\nb5: S; ret\nb6: ret",
        r"
b0
loop L0 continue=b4 {
  if (b1) {} else break L0
  if (b2) {} else {
    if (b3) {} else continue L0
  }
  b6 return
  b4
}
b5 return
",
        0,
        0,
    );
}

/// A chain of jump blocks that ends in a return is copied as a whole: each copy runs the same
/// blocks in the same order.
#[test]
fn chains_are_copied_whole() {
    check(
        "b0: S; if b1 b3\nb1: S; if b6 b2\nb2: S; jump b5\nb3: S; if b6 b4\nb4: S; jump b5\n\
         b5: S; if b6 b7\nb6: P; jump b8\nb7: S; ret\nb8: P; ret",
        r"
if (b0) {
  if (b1) {
    b6
    b8 return
  }
  b2
} else {
  if (b3) {
    b6 (copy)
    b8 return (copy)
  }
  b4
}
if (b5) {} else {
  b7 return
}
b6 (copy)
b8 return (copy)
",
        0,
        4,
    );
}

/// An exit of two statements with an effect, or one that tests and has an effect, is written
/// once: the other ways in jump to it, as the source's `goto cleanup;` does. Too large to copy
/// as well: forty-one computations.
#[test]
fn exits_with_effects_keep_their_goto() {
    let large = format!("b6: {}ret", "P; ".repeat(41));
    for exit in ["b6: S; S; ret", "b6: if b8 b9\nb8: S; ret\nb9: P; ret", large.as_str()] {
        let spec = format!(
            "b0: S; if b1 b3\nb1: S; if b6 b2\nb2: S; jump b5\nb3: S; if b6 b4\nb4: S; jump b5\n\
             b5: S; if b6 b7\n{exit}\nb7: S; ret"
        );
        let structured = structure_spec(&spec);
        assert_eq!((structured.metrics.c_gotos(), structured.metrics.copies), (2, 0), "{}", structured.text);
    }
}

/// One statement and the exit: copied (`*p = 0; return;` reads as well as a jump to it).
#[test]
fn one_statement_exits_are_copied() {
    let spec = "b0: S; if b1 b3\nb1: S; if b6 b2\nb2: S; jump b5\nb3: S; if b6 b4\nb4: S; jump b5\n\
                b5: S; if b6 b7\nb6: S; ret\nb7: S; ret";
    let structured = structure_spec(spec);
    assert_eq!((structured.metrics.c_gotos(), structured.metrics.copies), (0, 2), "{}", structured.text);
}

/// Copies never cost a goto, and never add more blocks than the function has; the same
/// holds for structured programs, where they replace most gotos to shared exits.
#[test]
fn copies_are_bounded_and_only_remove_gotos() {
    let (mut with, mut without) = (Metrics::default(), Metrics::default());
    for seed in 0..600u64 {
        let mut rng = Rng::new(seed);
        let graph = if seed % 2 == 0 {
            let n = 2 + rng.below(40);
            random_graph(&mut rng, n, true, seed % 4 == 0)
        } else {
            let mut program =
                random_program(&mut rng, ProgramOptions { max_depth: 4, ..ProgramOptions::DEFAULT });
            program.graph.simplify();
            program.graph
        };
        let func = graph.to_function();
        let copied = structure_all_modes(&func).metrics;
        let plain = structure_checked(&func, &NO_COPIES).metrics;
        assert!(
            copied.copies <= copied.blocks,
            "seed {seed}: {} copies of {} blocks",
            copied.copies,
            copied.blocks
        );
        with.add(&copied);
        without.add(&plain);
    }
    println!(
        "gotos {} -> {} with {} copies ({} instructions) of {} blocks",
        without.c_gotos(),
        with.c_gotos(),
        with.copies,
        with.copied_insts,
        with.blocks
    );
    assert!(with.copies > 100, "{}", with.copies);
    assert!(with.c_gotos() < without.c_gotos());
}

/// A guard: a test whose one way out is the return that follows, opposite a body of a few
/// blocks. The test returns on the spot and the body does not nest. A smaller body stays
/// nested, without a copy.
#[test]
fn guards_return_on_the_spot() {
    check(
        "b0: S; if b1 b6\nb1: S; if b2 b3\nb2: S; jump b4\nb3: S; jump b4\nb4: S; jump b5\nb5: S; jump b6\nb6: P; ret",
        r"
if (b0) {} else {
  b6 return
}
if (b1) {
  b2
} else {
  b3
}
b4
b5
b6 return (copy)
",
        0,
        1,
    );
    check(
        "b0: S; if b1 b3\nb1: S; jump b2\nb2: S; jump b3\nb3: S; ret",
        r"
if (b0) {
  b1
  b2
}
b3 return
",
        0,
        0,
    );
}

/// A tail that tests: `if (c) return a; return b;` entered from two places that cannot fall
/// into it. Each gets a copy of the whole `if`, condition included.
#[test]
fn branching_tails_are_copied() {
    check(
        "b0: S; if b1 b3\nb1: S; if b5 b2\nb2: S; jump b8\nb3: S; if b5 b4\nb4: S; jump b8\n\
         b5: P; if b6 b7\nb6: P; ret\nb7: P; ret\nb8: S; if b5 b9\nb9: S; ret",
        r"
if (b0) {
  if (b1) {
    if (b5) {
      b6 return
    }
    b7 return
  }
  b2
} else {
  if (b3) {
    if (b5) (copy) {
      b6 return (copy)
    }
    b7 return (copy)
  }
  b4
}
if (b8) {} else {
  b9 return
}
if (b5) (copy) {
  b6 return (copy)
}
b7 return (copy)
",
        0,
        6,
    );
}

/// A copied return that is also a loop exit: the loop leaves it by a copy inside, and its
/// place after the loop, after another return, is entered from nowhere. That place is not
/// printed (it was dead code in C).
#[test]
fn copies_nothing_enters_are_removed() {
    check(
        "b0: if b6 b1\nb1: S; if b7 b2\nb2: if b5 b3\nb3: S; ret\nb4: if b8 b5\nb5: if b4 b6\nb6: P; ret\n\
         b7: S; ret\nb8: S; ret",
        r"
if (b0) {
  b6 return
}
if (b1) {
  b7 return
}
if (b2) {} else {
  b3 return
}
loop L0 do-while continue=b4 {
  if (b5) {} else {
    b6 return (copy)
  }
  if (b4) break L0
}
b8 return
",
        0,
        1,
    );
}
