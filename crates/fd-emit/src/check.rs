//! The validity check of the lowering: the AST and the IR must behave the same.

use fd_ir::{EventKind, HashOracle, Interp, Memory, RegSet, RegState, Trace, TraceCompare};

use crate::{AstInterp, EmitInput, EmitScratch};

/// Reusable state of [`AstChecker::check`].
pub struct AstChecker {
    interp: Interp,
    ast_interp: AstInterp,
    ir_trace: Trace,
    ast_trace: Trace,
    /// The function with the snapshot entries the text leaves out removed.
    narrowed: fd_ir::Function,
    /// Instructions the IR interpreter may execute per run. A run that needs more is compared up
    /// to the events it produced.
    pub step_limit: u64,
}

impl Default for AstChecker {
    fn default() -> AstChecker {
        AstChecker::new()
    }
}

impl AstChecker {
    pub fn new() -> AstChecker {
        AstChecker {
            interp: Interp::default(),
            ast_interp: AstInterp::default(),
            ir_trace: Trace::default(),
            ast_trace: Trace::default(),
            narrowed: fd_ir::Function::new(&fd_ir::test_isa::ISA),
            step_limit: 20_000,
        }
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
        check_frame(&scratch.ast)?;
        let isa = input.func.isa();
        // The text states the IR minus the snapshot entries it leaves out (facts, and registers
        // that provably carry nothing): that program is what the AST must match.
        let func = if crate::lower::narrow(input, &mut self.narrowed) { &self.narrowed } else { input.func };
        for &seed in seeds {
            let regs = RegState::random(isa, seed);
            let oracle = || {
                let mut oracle = HashOracle::new(seed);
                oracle.scribble = seed & 1 == 1;
                oracle.scribble_skip = RegSet::from_regs(&[input.abi.sp]);
                oracle
            };
            let mut memory = Memory::new(seed);
            self.interp.run(func, &regs, &mut memory, &mut oracle(), self.step_limit, &mut self.ir_trace);
            memory.reset(seed);
            // A run cut off by the step limit is compared on the events both produced: when the
            // IR's was, the AST needs to produce no more events than it did.
            let cut =
                |trace: &Trace| matches!(trace.events.last().map(|e| e.kind), Some(EventKind::StepLimit));
            let event_limit = if cut(&self.ir_trace) { self.ir_trace.events.len() - 1 } else { usize::MAX };
            // The AST executes fewer, larger steps than the IR: the same budget is ample.
            self.ast_interp.run_until(
                &scratch.ast,
                isa,
                input.abi.sp,
                &regs,
                &mut memory,
                &mut oracle(),
                self.step_limit.saturating_mul(4),
                event_limit,
                &mut self.ast_trace,
            );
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

/// The text names frame locations as C variables (`local_18`, the stack parameter `a8`): each
/// is its own storage in C, so an access the text prints through one must lie inside it. The
/// interpreters see one stack, so this is checked on the tree: every load and store whose address
/// is a frame address stays inside the object that holds its first byte, and a parameter's object
/// is a scalar (C has no array parameters: an array's name would be read as its address).
pub fn check_frame(ast: &crate::Ast) -> Result<(), String> {
    use crate::ast::{Expr, Stmt};
    let inside = |addr: crate::ExprId, bytes: Option<u32>| -> Result<(), String> {
        let Expr::FrameAddr(offset) = ast.expr(addr) else { return Ok(()) };
        let Some(object) = ast.frame_object(offset) else {
            return Err(format!("frame: an access at entry sp {offset:+#x} is in no frame object"));
        };
        let end = offset.saturating_add(i64::from(bytes.unwrap_or(0)));
        if end > object.offset + i64::from(object.size) {
            return Err(format!(
                "frame: an access of {} bytes at entry sp {offset:+#x} reaches beyond the object at {:+#x} ({} bytes{})",
                bytes.unwrap_or(0),
                object.offset,
                object.size,
                if object.param.is_some() { ", a stack parameter" } else { "" }
            ));
        }
        Ok(())
    };
    for node in ast.exprs.iter() {
        if let Expr::Load(addr) = node.expr {
            inside(addr, node.ty.bytes())?;
        }
    }
    for node in ast.stmts.iter() {
        if let Stmt::Store { addr, value } = node.stmt {
            inside(addr, ast.ty(value).bytes())?;
        }
    }
    for object in &ast.frame {
        if object.param.is_some() && (!object.scalar || !matches!(object.size, 1 | 2 | 4 | 8 | 16)) {
            return Err(format!("frame: the stack parameter at {:+#x} is not a scalar", object.offset));
        }
    }
    Ok(())
}

/// Checks that the lowered form of `input`'s function behaves like the function itself: for each
/// seed, the trace of the AST interpreter must equal the trace of the IR interpreter. This is
/// what `--verify` runs per function.
pub fn check_ast(input: &EmitInput<'_>, seeds: &[u64]) -> Result<(), String> {
    AstChecker::new().check(input, &mut EmitScratch::new(), seeds)
}
