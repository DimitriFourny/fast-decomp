//! The validity check of the lowering: the AST and the IR must behave the same.

use fd_ir::{EventKind, HashOracle, Interp, Memory, RegSet, RegState, Trace, TraceCompare};

use crate::{AstInterp, CallFact, EmitInput, EmitScratch, Facts};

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
    /// Run [`check_likely`] too (default). Tests that give the lowering random facts turn it off:
    /// those facts hide computation on purpose, which the analysis' facts never may.
    pub check_likely: bool,
    likely: LikelyScratch,
}

/// Buffers of [`check_likely`].
#[derive(Default)]
pub struct LikelyScratch {
    with: Vec<fd_ir::Inst>,
    without: Vec<fd_ir::Inst>,
    args: Vec<fd_ir::Inst>,
    ranges: Vec<(usize, usize)>,
    hidden: Vec<fd_ir::Inst>,
    served: Vec<fd_ir::Inst>,
    stack: Vec<fd_ir::Inst>,
    seen: Vec<fd_ir::Inst>,
    lower: crate::LowerScratch,
    ast: crate::Ast,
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
            check_likely: true,
            likely: LikelyScratch::default(),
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
        if self.check_likely {
            check_likely(input, &mut self.likely)?;
        }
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

/// A `likely` fact may change names, types and the shape of a declaration, never the computation
/// the text shows (ARCHITECTURE.md, "Three statuses"). Checked by presenting the function twice:
/// with its facts, and with the `likely` ones taken back (a `likely` result, `void` or a register
/// of some width: the `return` of the first integer and first vector result registers, whole; a
/// call whose argument list is `likely`: its whole snapshot,
/// with the proven narrowings kept). Every computation the second presentation prints (a pure
/// operation or a load that is no copy and no constant) must be printed by the first: a `likely`
/// decision must not leave out of the text what the code computes.
pub fn check_likely(input: &EmitInput<'_>, s: &mut LikelyScratch) -> Result<(), String> {
    let facts = input.facts;
    let likely_result = facts.result.is_some_and(|r| r.likely);
    let likely_calls = facts.calls.iter().any(|c| c.likely);
    if input.options.raw || (!likely_result && !likely_calls) {
        return Ok(());
    }
    crate::lower::printed_computation(input, *facts, &mut s.lower, &mut s.ast, &mut s.with);
    // The facts without the likely decisions.
    let func = input.func;
    // Registers whose clobbered value (`__clobbered_rsi`) the function reads: it keeps a value
    // there across calls (a callee that preserves it in fact); a merge in such a register at a
    // call is that kept value, no argument (INTERFACE.md section 3).
    let mut kept = fd_ir::RegSet::EMPTY;
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            func.for_each_use(inst, |v| {
                let data = func.inst(v);
                if data.op == fd_ir::Op::Undef && data.undef_reason() == fd_ir::UndefReason::Clobber {
                    kept.insert(data.reg());
                }
            });
        }
    }
    s.args.clear();
    s.ranges.clear();
    for fact in facts.calls {
        let start = s.args.len();
        if fact.likely {
            let site = func.inst(fact.call).site();
            let regs = func.site_reads(site);
            let args = func.args(fact.call);
            let head = args.len() - regs.len().min(args.len());
            // The argument registers: what an argument list can show (a value an unknown callee
            // takes in another register, MSVC's guard dispatch target in `rax`, is a limit of the
            // presentation, EMIT.md section 9).
            // Win64 passes one argument per position, in its integer or its vector register: a
            // position whose register the list shows does not show the other one too.
            let abi = input.abi;
            let shown = |reg: fd_ir::RegId| {
                regs.iter().zip(&args[head..]).any(|(&r, v)| r == reg && fact.args.contains(v))
            };
            for (&reg, &value) in regs.iter().zip(&args[head..]) {
                let int = abi.int_args.iter().position(|&r| r == reg);
                let vec = abi.vec_args.iter().position(|&r| r == reg);
                if (int.is_none() && vec.is_none())
                    || (kept.contains(reg) && func.op(value) == fd_ir::Op::Param)
                {
                    continue;
                }
                if abi.args_share_positions && !shown(reg) {
                    let other = match (int, vec) {
                        (Some(k), _) => abi.vec_args.get(k),
                        (_, Some(k)) => abi.int_args.get(k),
                        _ => None,
                    };
                    if other.is_some_and(|&o| shown(o)) {
                        continue;
                    }
                }
                s.args.push(value);
            }
        }
        s.ranges.push((start, s.args.len()));
    }
    let calls: Vec<CallFact<'_>> = facts
        .calls
        .iter()
        .zip(&s.ranges)
        .map(|(fact, &(a, b))| {
            if fact.likely {
                CallFact {
                    args: &s.args[a..b],
                    unset: &[],
                    removable_stores: &[],
                    vcall: None,
                    this_cast: None,
                    likely: false,
                    ..*fact
                }
            } else {
                *fact
            }
        })
        .collect();
    // A likely result (`void`, a register, a width): the ABI's first integer and first vector
    // result registers returned whole (the choice the analysis makes; a second result register,
    // `rdx` of a pair, is a limit of the result model: INTERFACE.md section 8).
    let mut first = [fd_ir::RegId(0); 2];
    let mut n = 0;
    for &reg in [input.abi.int_results.first(), input.abi.vec_results.first()].into_iter().flatten() {
        first[n] = reg;
        n += 1;
    }
    let result = match facts.result {
        Some(r) if r.likely => {
            Some(crate::ResultFact { regs: &first[..n], ty: None, bits: 0, likely: false })
        }
        other => other,
    };
    let proven = Facts { result, calls: &calls, ..*facts };
    crate::lower::printed_computation(input, proven, &mut s.lower, &mut s.ast, &mut s.without);
    // The computations only the second presentation prints.
    s.hidden.clear();
    let mut with = s.with.iter().peekable();
    for &inst in &s.without {
        while with.next_if(|&&w| w < inst).is_some() {}
        if with.peek() != Some(&&inst) {
            s.hidden.push(inst);
        }
    }
    // A load is no computation here: premise P7 lets the text drop a load nothing uses, and the
    // address computed for it (the entry of a resolved switch's jump table) with it.
    s.stack.clear();
    s.stack.extend(s.hidden.iter().copied().filter(|&i| func.op(i) == fd_ir::Op::Load));
    s.seen.clear();
    while let Some(v) = s.stack.pop() {
        if s.seen.contains(&v) || s.seen.len() > 4096 {
            continue;
        }
        s.seen.push(v);
        if let Ok(i) = s.hidden.binary_search(&v) {
            s.hidden.remove(i);
            s.stack.extend_from_slice(func.args(v));
        } else if is_copy(func.op(v)) {
            s.stack.extend_from_slice(func.args(v));
        } else if func.op(v) == fd_ir::Op::Param {
            push_incoming(input, v, &mut s.stack);
        }
    }
    // A hidden computation an operation outside the hidden set also uses serves that operation
    // too, which neither presentation prints (a value also handed on in a callee-saved register
    // to code reached by a jump): its absence is no decision of the likely facts.
    s.served.clear();
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            let op = func.op(inst);
            if op.has_site() || is_copy(op) || s.hidden.binary_search(&inst).is_ok() {
                continue;
            }
            for &arg in func.args(inst) {
                if s.hidden.binary_search(&arg).is_ok() {
                    s.served.push(arg);
                }
            }
        }
    }
    s.served.sort_unstable();
    s.served.dedup();
    let served = &s.served;
    s.hidden.retain(|h| served.binary_search(h).is_err());
    // A hidden computation computed from another one (through copies): a chain or a loop the
    // likely facts leave out. One operation alone on values the text prints anyway is an
    // instruction's second output (the quotient beside a remainder, the scaled index beside an
    // address), which INTERFACE.md section 5 lets a likely result leave out.
    for &inst in &s.hidden {
        s.stack.clear();
        s.seen.clear();
        s.stack.extend_from_slice(func.args(inst));
        while let Some(v) = s.stack.pop() {
            if s.seen.len() > 4096 || s.seen.contains(&v) {
                continue;
            }
            s.seen.push(v);
            if s.hidden.binary_search(&v).is_ok() {
                return Err(format!(
                    "likely: the text leaves out a computation its likely facts hide: {} at {} from {} at {} ({})",
                    func.op(inst).name(),
                    func.inst_va(inst),
                    func.op(v).name(),
                    func.inst_va(v),
                    if likely_result && likely_calls {
                        "a likely result or argument list"
                    } else if likely_result {
                        "a likely result"
                    } else {
                        "a likely argument list"
                    }
                ));
            }
            match func.op(v) {
                op if is_copy(op) => s.stack.extend_from_slice(func.args(v)),
                fd_ir::Op::Param => push_incoming(input, v, &mut s.stack),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Pushes the arguments every edge passes to block parameter `param`.
fn push_incoming(input: &EmitInput<'_>, param: fd_ir::Inst, out: &mut Vec<fd_ir::Inst>) {
    let func = input.func;
    let Some(block) = func.inst_block(param) else { return };
    let Some(index) = func.block_params(block).position(|p| p == param) else { return };
    for &edge in input.cfg.pred_edges(block) {
        if let Some(&arg) = func.edge_args(edge).get(index) {
            out.push(arg);
        }
    }
}

/// Operations that copy bits of their operands (no computation for [`check_likely`]).
fn is_copy(op: fd_ir::Op) -> bool {
    use fd_ir::Op;
    matches!(op, Op::ZExt | Op::SExt | Op::Trunc | Op::Extract | Op::Insert | Op::Concat)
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
