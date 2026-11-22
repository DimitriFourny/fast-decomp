//! Helpers for the stack tests: functions in the IR text form (x86-64 registers), run through
//! `fd_analysis::analyze`, verified, and checked with the frame-aware equivalence checker.

#![allow(dead_code)]

use fd_analysis::check::{FrameCheckOptions, FrameChecker};
use fd_analysis::stack::{EscapeRule, FrameInfo, StackContext};
use fd_analysis::{AnalysisScratch, AnalysisStats, Context, Facts, analyze};
use fd_ir::{AbiDesc, Function, Va, parse, print_canonical, verify};

pub use fd_x86::{SYSV, WIN64};

/// `body` (blocks and instructions) as a function at 0x1000.
pub fn function(body: &str) -> Function {
    let mut text = String::from("func @0x1000 isa=x86-64 form=ssa {\n");
    for line in body.trim().lines() {
        text.push_str(line.trim());
        text.push('\n');
    }
    text.push_str("}\n");
    parse(&text, &fd_x86::ISA).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

pub fn canonical(func: &Function) -> String {
    let mut text = String::new();
    print_canonical(func, &mut text);
    text
}

pub struct Run {
    pub before: Function,
    /// Compacted.
    pub after: Function,
    pub frame: FrameInfo,
    pub stats: AnalysisStats,
}

/// Analyses `body` with `abi` and `ctx`; checks that input and result verify and that they agree
/// under the frame checker (`is_check` names the calls that may disappear).
pub fn analyze_with(body: &str, abi: &AbiDesc, ctx: &StackContext) -> Run {
    let before = function(body);
    if let Err(violations) = verify(&before) {
        panic!("the test input does not verify: {}\n{}", violations[0], canonical(&before));
    }
    let mut work = before.clone();
    let mut facts = Facts::default();
    let mut scratch = AnalysisScratch::new();
    let stats = analyze(
        &mut work,
        abi,
        &Context { stack: *ctx, interface: Default::default(), types: Default::default() },
        &mut facts,
        &mut scratch,
    );
    if let Err(violations) = verify(&work) {
        panic!("the result does not verify: {}\n{}", violations[0], canonical(&work));
    }
    let options = FrameCheckOptions {
        runs: 64,
        seed: 7,
        step_limit: 10_000,
        sp: abi.sp,
        shadow_space: abi.shadow_space,
        object_bytes: 64,
        escape_rule: ctx.escape_rule,
        frame: &facts.frame,
        is_check: ctx.canary.is_check,
        canary: ctx.canary.sources,
        independent_answers: false,
    };
    if let Err(mismatch) = FrameChecker::new().check(&before, &work, &options) {
        panic!("{mismatch}\n--- before\n{}--- after\n{}", canonical(&before), canonical(&work));
    }
    let mut after = Function::new(&fd_x86::ISA);
    work.compact_into(&mut after);
    Run { before, after, frame: facts.frame, stats }
}

pub fn analyze_sysv(body: &str) -> Run {
    analyze_with(body, &SYSV, &StackContext::default())
}

pub fn analyze_win64(body: &str) -> Run {
    analyze_with(body, &WIN64, &StackContext::default())
}

pub fn floor_rule() -> StackContext<'static> {
    StackContext { escape_rule: EscapeRule::Floor, ..StackContext::default() }
}

impl Run {
    /// The result is `expected` (a body as `function` takes it), up to numbering.
    #[track_caller]
    pub fn expect(&self, expected: &str) {
        let expected = function(expected);
        assert!(
            self.after.structural_eq(&expected),
            "unexpected result:\n--- got\n{}--- expected\n{}",
            canonical(&self.after),
            canonical(&expected)
        );
    }

    /// The analysis changed nothing.
    #[track_caller]
    pub fn unchanged(&self) {
        assert!(
            self.after.structural_eq(&self.before),
            "changed:\n--- before\n{}--- after\n{}",
            canonical(&self.before),
            canonical(&self.after)
        );
    }

    pub fn slot(&self, offset: i64) -> &fd_analysis::stack::Slot {
        self.frame
            .slots
            .iter()
            .find(|s| s.base == fd_analysis::stack::Base::Entry && s.offset == offset)
            .unwrap_or_else(|| panic!("no slot at {offset}: {:#?}", self.frame.slots))
    }
}

/// A predicate matching one static target.
pub fn target_is(va: u64) -> impl Fn(Va) -> bool {
    move |t| t == Va(va)
}

/// Number of loads and stores of `func`.
pub fn memory_ops(func: &Function) -> usize {
    func.blocks()
        .flat_map(|b| func.block_insts(b))
        .filter(|&i| matches!(func.op(i), fd_ir::Op::Load | fd_ir::Op::Store))
        .count()
}
