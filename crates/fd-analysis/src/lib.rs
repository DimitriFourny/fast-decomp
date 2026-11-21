//! Per-function analysis after `fd_opt::optimize`: today the stack frame (`stack`, see
//! `docs/STACK.md`); call interfaces, summaries and types follow in the same driver. `docs/DESIGN.md`
//! gives this crate's role.
//!
//! - [`analyze`]: the driver the pipeline calls per function.
//! - [`stack`]: frame addresses, slot promotion, saved registers, balance, call-site stack facts,
//!   stack inputs, stack protector.
//! - [`check`]: the frame-aware equivalence check (validity check V3) for tests and self checks.

pub mod check;
pub mod stack;

use fd_ir::{AbiDesc, Function};
use fd_opt::{SimplifyScratch, SimplifyStats, simplify};

use stack::{FrameInfo, StackContext, StackScratch, StackStats, analyze_stack};

/// What the pipeline tells the analysis about the image.
#[derive(Clone, Copy, Default)]
pub struct Context<'a> {
    pub stack: StackContext<'a>,
}

/// What the analysis found out about one function. Reused across functions.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub frame: FrameInfo,
}

/// Reusable state: one per worker thread.
#[derive(Default)]
pub struct AnalysisScratch {
    pub stack: StackScratch,
    pub simplify: SimplifyScratch,
}

impl AnalysisScratch {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct AnalysisStats {
    pub input_insts: u32,
    pub output_insts: u32,
    pub stack: StackStats,
    /// The re-simplification, when the stack analysis changed the function.
    pub simplify: Option<SimplifyStats>,
}

/// Analyses one SSA-form function in place: stack analysis, then re-simplification when it
/// changed something. Instruction ids in `out` refer to `func` as it is afterwards (the function is
/// not compacted; ids the simplifier removed are dropped from `out`).
pub fn analyze(
    func: &mut Function,
    abi: &AbiDesc,
    ctx: &Context,
    out: &mut Facts,
    scratch: &mut AnalysisScratch,
) -> AnalysisStats {
    let mut stats = AnalysisStats { input_insts: func.num_live_insts() as u32, ..AnalysisStats::default() };
    stats.stack = analyze_stack(func, abi, &ctx.stack, &mut out.frame, &mut scratch.stack);
    if stats.stack.changed {
        stats.simplify = Some(simplify(func, &mut scratch.simplify));
        out.frame.retain_live(func);
    }
    stats.output_insts = func.num_live_insts() as u32;
    stats
}
