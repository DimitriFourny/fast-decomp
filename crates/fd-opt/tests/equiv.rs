//! The equivalence check (`fd_opt::equiv`, validity check V3) on runs that hit the step limit:
//! on both sides the run is compared on the events both produced; on one side only, the other
//! side ended, and the one that did not end must end within a bounded number of steps more, or
//! the functions differ (an endless cycle a pass made would otherwise pass every check).

use fd_ir::{Function, parse, test_isa};
use fd_opt::equiv::{EquivChecker, EquivOptions};

fn function(body: &str) -> Function {
    let text = format!("func @0x0 isa=test form=ssa {{\n{}\n}}\n", body.trim());
    parse(&text, &test_isa::ISA).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

/// A loop of 100 iterations that stores its counter, with `padding` unused additions per
/// iteration (steps that change nothing).
fn counting(padding: usize) -> Function {
    let mut pad = String::new();
    for i in 0..padding {
        pad.push_str(&format!("  v{}:64 = add v1, v2\n", 100 + i));
    }
    function(&format!(
        "
b0:
  v0:64 = const 0
  v2:64 = const 1
  v4:64 = const 100
  v6:64 = entryreg r1
  jump b1(v0)
b1(v1:64):
{pad}  v3:64 = add v1, v2
  store v6, v3
  v5:1 = ult v3, v4
  branch v5, b1(v3), b2
b2:
  return [r0=v3]"
    ))
}

/// The same stores as `counting`, then the loop never ends: its exit test is always false.
fn endless() -> Function {
    function(
        "
b0:
  v0:64 = const 0
  v2:64 = const 1
  v4:64 = const 100
  v6:64 = entryreg r1
  jump b1(v0)
b1(v1:64):
  v3:64 = add v1, v2
  store v6, v3
  v5:1 = ult v3, v4
  v7:1 = const 1
  branch v7, b1(v3), b2
b2:
  return [r0=v3]",
    )
}

fn options(step_limit: u64) -> EquivOptions {
    EquivOptions { runs: 4, step_limit, ..EquivOptions::default() }
}

#[test]
fn a_function_that_no_longer_ends_differs() {
    // The step limit cuts the second function after the first has returned: before this rule
    // the run compared the stores both made and passed.
    let error = EquivChecker::new().check(&counting(0), &endless(), &options(2_000)).unwrap_err();
    assert!(error.difference.contains("before returns after"), "{error}");
    assert!(error.difference.contains("after does not end within"), "{error}");
}

#[test]
fn a_function_that_now_ends_differs() {
    let error = EquivChecker::new().check(&endless(), &counting(0), &options(2_000)).unwrap_err();
    assert!(error.difference.contains("after returns after"), "{error}");
    assert!(error.difference.contains("before does not end within"), "{error}");
}

#[test]
fn a_slower_function_that_ends_is_run_to_its_end() {
    // 100 iterations of 5 steps against 100 of 25: the step limit cuts the second only. It runs
    // again with room for more steps, ends, and agrees.
    let stats = EquivChecker::new().check(&counting(0), &counting(20), &options(1_000)).unwrap();
    assert_eq!(stats.step_limited, 0, "{stats:?}");
    // Cut on both sides: compared on what both produced, as before.
    let stats = EquivChecker::new().check(&endless(), &endless(), &options(1_000)).unwrap();
    assert_eq!(stats.step_limited, 4, "{stats:?}");
}

#[test]
fn a_difference_before_the_cut_is_still_found() {
    let other = function(
        "
b0:
  v6:64 = entryreg r1
  v0:64 = const 7
  store v6, v0
  return [r0=v0]",
    );
    let error = EquivChecker::new().check(&endless(), &other, &options(1_000)).unwrap_err();
    assert!(!error.difference.contains("does not end"), "{error}");
}

#[test]
fn a_long_straight_line_folded_away_is_not_a_difference() {
    // The simplifier folds a chain of thousands of instructions to a few (bun's 0x5753050: a
    // lifted chain of constant comparisons, 33 steps optimized): the lifted side is cut by the
    // step limit, then runs to its end within twice its own instructions.
    let mut chain = String::from("b0:\n  v0:64 = const 0\n  v1:64 = const 1\n");
    let mut last = "v0".to_string();
    for i in 0..3000 {
        chain.push_str(&format!("  v{}:64 = add {last}, v1\n", 10 + i));
        last = format!("v{}", 10 + i);
    }
    chain.push_str(&format!("  return [r0={last}]"));
    let folded = function("b0:\n  v0:64 = const 3000\n  return [r0=v0]");
    let stats = EquivChecker::new().check(&function(&chain), &folded, &options(1_000)).unwrap();
    assert_eq!(stats.step_limited, 0, "{stats:?}");
}
