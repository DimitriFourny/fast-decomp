//! The validity check of the lowering: the AST and the IR must behave the same.

use fd_ir::{EventKind, HashOracle, Interp, Memory, RegSet, RegState, Trace, TraceCompare};

use crate::{AstInterp, EmitInput, EmitScratch};

/// Reusable state of [`AstChecker::check`].
#[derive(Default)]
pub struct AstChecker {
    interp: Interp,
    ast_interp: AstInterp,
    ir_trace: Trace,
    ast_trace: Trace,
    /// Instructions the IR interpreter may execute per run. A run that needs more is compared up
    /// to the events it produced.
    pub step_limit: u64,
}

impl AstChecker {
    pub fn new() -> AstChecker {
        AstChecker { step_limit: 20_000, ..AstChecker::default() }
    }

    /// Lowers the function of `input` into `scratch.ast` and runs it and the IR on one random
    /// register state, memory and oracle per seed (odd seeds let calls scribble over memory).
    /// Returns the first difference between the two traces.
    pub fn check(
        &mut self,
        input: &EmitInput<'_>,
        scratch: &mut EmitScratch,
        seeds: &[u64],
    ) -> Result<(), String> {
        crate::lower(input, scratch);
        let isa = input.func.isa();
        for &seed in seeds {
            let regs = RegState::random(isa, seed);
            let oracle = || {
                let mut oracle = HashOracle::new(seed);
                oracle.scribble = seed & 1 == 1;
                oracle.scribble_skip = RegSet::from_regs(&[input.abi.sp]);
                oracle
            };
            let mut memory = Memory::new(seed);
            self.interp.run(
                input.func,
                &regs,
                &mut memory,
                &mut oracle(),
                self.step_limit,
                &mut self.ir_trace,
            );
            memory.reset(seed);
            // The AST executes fewer, larger steps than the IR: the same budget is ample.
            self.ast_interp.run(
                &scratch.ast,
                isa,
                input.abi.sp,
                &regs,
                &mut memory,
                &mut oracle(),
                self.step_limit.saturating_mul(4),
                &mut self.ast_trace,
            );
            // A run cut off by the step limit is compared on the events both produced.
            let cut =
                |trace: &Trace| matches!(trace.events.last().map(|e| e.kind), Some(EventKind::StepLimit));
            if cut(&self.ir_trace) || cut(&self.ast_trace) {
                if cut(&self.ir_trace) {
                    self.ir_trace.events.pop();
                }
                if cut(&self.ast_trace) {
                    self.ast_trace.events.pop();
                }
                let common = self.ir_trace.events.len().min(self.ast_trace.events.len());
                self.ir_trace.events.truncate(common);
                self.ast_trace.events.truncate(common);
            }
            let compare = TraceCompare::default();
            if let Some(difference) = self.ir_trace.first_difference(&self.ast_trace, &compare, isa) {
                return Err(format!("seed {seed}: IR (left) and AST (right) differ: {difference}"));
            }
        }
        Ok(())
    }
}

/// Checks that the lowered form of `input`'s function behaves like the function itself: for each
/// seed, the trace of the AST interpreter must equal the trace of the IR interpreter. This is
/// what `--verify` runs per function.
pub fn check_ast(input: &EmitInput<'_>, seeds: &[u64]) -> Result<(), String> {
    AstChecker::new().check(input, &mut EmitScratch::new(), seeds)
}
