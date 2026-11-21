//! The per-function pipeline and the reusable state of one worker thread.
//!
//! graph → lift → optimize → [analysis] → `Cfg`/`DomTree` → structure → text.
//! A [`Worker`] owns every buffer these stages use; after the first functions it allocates
//! nothing per function (tested with a counting allocator).

use std::any::Any;
use std::borrow::Cow;
use std::fmt::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;
use std::time::Instant;

use fd_core::{BlockEnd, DiagCode, Diagnostic, FuncGraph, FuncGraphBuilder, Severity, Va};
use fd_discover::FuncId;
use fd_image::Bytes;
use fd_ir::{Cfg, DomTree, Function, RegSet, Verifier, Violation};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::{OptScratch, build_ssa, optimize};
use fd_structure::{Metrics, Regions, StructureScratch, structure, verify_regions};
use fd_x86::LiftScratch;

use crate::schedule::Schedule;
use crate::session::Session;
use crate::stats::{FuncStats, Stage, State};
use crate::text;

/// What a function publishes for its callers. It carries nothing yet: `fd-analysis` will fill
/// it (parameters really read, results, preserved registers, `noreturn`), and the lifter will
/// consume it through its call-site hook. The scheduler already guarantees that a caller is
/// processed after the summaries of all its callees outside its own call-graph cycle exist.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Summary {}

/// The checkers `--verify` runs after each stage.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VerifyOptions {
    /// Random states on which V3 (`fd_opt::equiv`) compares the lifted and the optimized IR.
    pub equiv_runs: u32,
    /// Instructions each side may execute per V3 run.
    pub step_limit: u64,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        VerifyOptions { equiv_runs: 4, step_limit: 4000 }
    }
}

/// How a function is presented.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct TextOptions {
    /// Keep the machine address of every statement (`; @0x…` in the IR text).
    pub addresses: bool,
}

/// What to do with one function.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Work {
    /// Only what the callers need: the summary. No stage produces a summary yet, so this
    /// runs nothing today.
    SummaryOnly,
    /// Every stage and the text.
    Full { verify: Option<VerifyOptions>, text: TextOptions },
}

/// The IR stage `Session::ir_text` prints.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IrStage {
    /// Register form, as the lifter wrote it.
    Lifted,
    /// SSA form before simplification.
    Ssa,
    /// After `fd_opt::optimize`.
    Optimized,
}

/// The result of one function, borrowed from the worker that produced it.
#[derive(Debug)]
pub struct FuncOutput<'w> {
    pub id: FuncId,
    pub state: State,
    /// The function's text (empty for a summary-only run).
    pub text: &'w str,
    pub summary: Summary,
    /// What the stages did not understand, internal errors and verification failures.
    pub diagnostics: &'w [Diagnostic],
    pub stats: FuncStats,
}

/// The summaries of the functions done so far, as one function's callees see them.
#[derive(Clone, Copy)]
pub(crate) struct Callees<'a> {
    pub schedule: &'a Schedule,
    pub summaries: &'a [OnceLock<Summary>],
}

/// All per-function scratch state of one thread.
pub struct Worker {
    builder: FuncGraphBuilder,
    graph: FuncGraph,
    lift: LiftScratch,
    func: Function,
    /// The lifted function, kept for V3 in verify mode.
    lifted: Function,
    /// A second function for the SSA check in verify mode.
    spare: Function,
    opt: OptScratch,
    cfg: Cfg,
    dom: DomTree,
    regions: Regions,
    structure: StructureScratch,
    verifier: Verifier,
    violations: Vec<Violation>,
    equiv: EquivChecker,
    text: String,
    diagnostics: Vec<Diagnostic>,
    stats: FuncStats,
    /// Unlifted counts of the lifter scratch a panic threw away.
    carried_unlifted: Vec<(fd_x86::Mnemonic, u32)>,
}

impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}

impl Worker {
    pub fn new() -> Worker {
        Worker {
            builder: FuncGraphBuilder::new(),
            graph: FuncGraph::new(),
            lift: LiftScratch::new(),
            func: Function::new(&fd_x86::ISA),
            lifted: Function::new(&fd_x86::ISA),
            spare: Function::new(&fd_x86::ISA),
            opt: OptScratch::new(),
            cfg: Cfg::new(),
            dom: DomTree::new(),
            regions: Regions::new(),
            structure: StructureScratch::new(),
            verifier: Verifier::new(),
            violations: Vec::new(),
            equiv: EquivChecker::new(),
            text: String::new(),
            diagnostics: Vec::new(),
            stats: FuncStats::default(),
            carried_unlifted: Vec::new(),
        }
    }

    /// Appends the instructions that became `Unknown` since this worker was created, per
    /// mnemonic (a mnemonic may appear twice).
    pub fn unlifted(&self, out: &mut Vec<(fd_x86::Mnemonic, u32)>) {
        out.extend_from_slice(&self.carried_unlifted);
        out.extend_from_slice(self.lift.unlifted());
    }

    /// Runs `work` on function `id`, isolating panics: a panic is recorded as an internal error
    /// with its message, the worker is rebuilt (its unlifted counts are carried over) and the
    /// result says so.
    ///
    /// `publish` receives the function's summary exactly once, as soon as it is known (before
    /// structuring and text, so that the driver can release the callers early); a function that
    /// fails before that point publishes the empty summary.
    pub(crate) fn run<'w>(
        &'w mut self,
        session: &Session,
        id: FuncId,
        work: Work,
        callees: Option<Callees<'_>>,
        publish: &mut dyn FnMut(Summary),
    ) -> FuncOutput<'w> {
        let mut published = false;
        let outcome = {
            let mut once = |summary: Summary| {
                if !published {
                    published = true;
                    publish(summary);
                }
            };
            catch_unwind(AssertUnwindSafe(|| self.process(session, id, work, callees, &mut once)))
        };
        if !published {
            publish(Summary::default());
        }
        let (state, summary) = match outcome {
            Ok(result) => result,
            Err(payload) => {
                let mut carried = std::mem::take(&mut self.carried_unlifted);
                carried.extend_from_slice(self.lift.unlifted());
                *self = Worker::new();
                self.carried_unlifted = carried;
                let message = format!("panic: {}", panic_message(&*payload));
                self.diagnostics.push(internal(session.program().function(id).entry(), message));
                self.text.clear();
                text::write_failed_header(
                    &mut self.text,
                    session,
                    id,
                    State::InternalError,
                    &self.diagnostics,
                );
                (State::InternalError, Summary::default())
            }
        };
        FuncOutput { id, state, text: &self.text, summary, diagnostics: &self.diagnostics, stats: self.stats }
    }

    fn process(
        &mut self,
        session: &Session,
        id: FuncId,
        work: Work,
        callees: Option<Callees<'_>>,
        publish: &mut dyn FnMut(Summary),
    ) -> (State, Summary) {
        self.text.clear();
        self.diagnostics.clear();
        self.stats = FuncStats::default();
        if let Some(callees) = callees {
            self.count_callee_summaries(session, id, callees);
        }
        let Work::Full { verify, text: text_options } = work else {
            publish(Summary::default());
            return (State::Ok, Summary::default());
        };
        let function = session.program().function(id);
        let entry = function.entry();
        if session.options().max_function_insts.is_some_and(|max| function.num_instructions() > max) {
            self.diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                code: DiagCode::SizeCutoff,
                va: Some(entry),
                message: Cow::Owned(format!(
                    "{} machine instructions, more than the cut-off of {}: not decompiled",
                    function.num_instructions(),
                    session.options().max_function_insts.unwrap_or(0)
                )),
            });
            text::write_failed_header(&mut self.text, session, id, State::SizeCutoff, &self.diagnostics);
            return (State::SizeCutoff, Summary::default());
        }

        let mut clock = Instant::now();
        if let Err(error) = self.build_graph(session, id) {
            self.diagnostics.push(internal(entry, format!("discovery produced an invalid graph: {error}")));
            text::write_failed_header(&mut self.text, session, id, State::InternalError, &self.diagnostics);
            return (State::InternalError, Summary::default());
        }
        self.lap(&mut clock, Stage::Graph);

        self.lift_function(session);
        self.lap(&mut clock, Stage::Lift);
        #[cfg(test)]
        crate::tests::maybe_panic(entry);
        let mut state = State::Ok;
        if let Some(options) = verify {
            if !self.check_ir("lift", entry, false) {
                return self.verify_failed(session, id);
            }
            self.func.compact_into(&mut self.lifted);
            // SSA construction alone, on a copy, so that the checked pipeline is the real one.
            self.func.compact_into(&mut self.spare);
            build_ssa(&mut self.spare, &mut self.opt.ssa);
            self.lap(&mut clock, Stage::Verify);
            if !self.check_ir("ssa", entry, true) {
                return self.verify_failed(session, id);
            }
            self.optimize_function();
            self.lap(&mut clock, Stage::Optimize);
            if !self.check_ir("optimize", entry, false) {
                return self.verify_failed(session, id);
            }
            if !self.check_equiv(session, entry, &options) {
                state = State::VerifyFailed;
            }
            self.lap(&mut clock, Stage::Verify);
        } else {
            self.optimize_function();
            self.lap(&mut clock, Stage::Optimize);
        }

        // [fd-analysis slots in here and computes the summary.]
        let summary = Summary::default();
        publish(summary);

        self.cfg.compute(&self.func);
        self.dom.compute(&self.func, &self.cfg);
        structure(&self.func, &self.cfg, &self.dom, &mut self.regions, &mut self.structure);
        self.stats.structure = Metrics::of(&self.func, &self.regions);
        self.lap(&mut clock, Stage::Structure);
        if verify.is_some() {
            if let Err(error) = verify_regions(&self.func, &self.cfg, &self.regions) {
                self.diagnostics.push(verify_error(entry, format!("verify(structure): {error}")));
                state = State::VerifyFailed;
            }
            self.lap(&mut clock, Stage::Verify);
        }

        text::write_header(&mut self.text, session, id, state, &self.graph, &self.stats, &self.diagnostics);
        let start = self.text.len();
        fd_ir::print(&self.func, &mut self.text);
        if !text_options.addresses {
            text::strip_provenance(&mut self.text, start);
        }
        self.lap(&mut clock, Stage::Emit);
        (state, summary)
    }

    fn lap(&mut self, clock: &mut Instant, stage: Stage) {
        let now = Instant::now();
        self.stats.add_time(stage, now - *clock);
        *clock = now;
    }

    fn count_callee_summaries(&mut self, session: &Session, id: FuncId, callees: Callees<'_>) {
        let own = callees.schedule.component_of(id);
        for edge in session.program().callees(id) {
            let callee = edge.function();
            if callees.schedule.component_of(callee) == own {
                self.stats.recursive_callees += 1;
            } else if callees.summaries[callee.index()].get().is_some() {
                self.stats.summaries_seen += 1;
            } else {
                self.stats.summaries_missing += 1;
            }
        }
    }

    fn build_graph(&mut self, session: &Session, id: FuncId) -> Result<(), fd_core::FuncGraphError> {
        session.program().function(id).graph(&mut self.builder, &mut self.graph)?;
        let stats = &mut self.stats;
        stats.blocks = self.graph.num_blocks() as u32;
        for block in self.graph.blocks().iter() {
            match block.end_kind {
                BlockEnd::IndirectJump => stats.unresolved_jumps += 1,
                BlockEnd::Invalid | BlockEnd::Unknown => stats.unknown_ends += 1,
                _ => {}
            }
        }
        stats.unproven_tables = self.graph.tables().iter().filter(|table| !table.bound_proven).count() as u32;
        Ok(())
    }

    fn lift_function(&mut self, session: &Session) {
        let image = session.image();
        let code = |va: Va, len: usize| match image.bytes_at(va.0, len as u64) {
            Bytes::Mapped(bytes) => Some(bytes),
            _ => None,
        };
        self.stats.lift = fd_x86::lift(&self.graph, &code, session.abi(), &mut self.func, &mut self.lift);
        self.diagnostics.extend(self.lift.diagnostics.iter().cloned());
    }

    fn optimize_function(&mut self) {
        let stats = optimize(&mut self.func, &mut self.opt);
        self.stats.ssa_insts = stats.ssa_insts;
        self.stats.opt_insts = stats.output_insts;
        self.stats.opt_blocks = stats.output_blocks;
    }

    /// Runs the IR verifier on the working function (or the SSA copy); records the first
    /// violation as a diagnostic.
    fn check_ir(&mut self, stage: &str, entry: Va, spare: bool) -> bool {
        let clock = Instant::now();
        self.violations.clear();
        let func = if spare { &self.spare } else { &self.func };
        self.verifier.verify(func, &mut self.violations);
        let ok = match self.violations.first() {
            None => true,
            Some(first) => {
                let more = self.violations.len() - 1;
                let mut message = format!("verify({stage}): {first}");
                if more > 0 {
                    let _ = write!(message, " (and {more} more)");
                }
                self.diagnostics.push(verify_error(entry, message));
                false
            }
        };
        self.stats.add_time(Stage::Verify, clock.elapsed());
        ok
    }

    fn check_equiv(&mut self, session: &Session, entry: Va, options: &VerifyOptions) -> bool {
        let mut skip = RegSet::EMPTY;
        skip.insert(session.abi().sp);
        let equiv = EquivOptions {
            runs: options.equiv_runs,
            seed: entry.0,
            step_limit: options.step_limit,
            scribble_skip: skip,
            ..EquivOptions::default()
        };
        match self.equiv.check(&self.lifted, &self.func, &equiv) {
            Ok(_) => true,
            Err(mismatch) => {
                self.diagnostics.push(verify_error(entry, format!("verify(equiv): {mismatch}")));
                false
            }
        }
    }

    fn verify_failed(&mut self, session: &Session, id: FuncId) -> (State, Summary) {
        self.text.clear();
        text::write_failed_header(&mut self.text, session, id, State::VerifyFailed, &self.diagnostics);
        (State::VerifyFailed, Summary::default())
    }

    /// Appends the IR of function `id` at `stage` to `out`.
    pub(crate) fn ir_text(
        &mut self,
        session: &Session,
        id: FuncId,
        stage: IrStage,
        options: TextOptions,
        out: &mut String,
    ) -> Result<(), String> {
        self.build_graph(session, id).map_err(|e| format!("discovery produced an invalid graph: {e}"))?;
        self.lift_function(session);
        match stage {
            IrStage::Lifted => {}
            IrStage::Ssa => build_ssa(&mut self.func, &mut self.opt.ssa),
            IrStage::Optimized => self.optimize_function(),
        }
        let start = out.len();
        fd_ir::print(&self.func, out);
        if !options.addresses {
            text::strip_provenance(out, start);
        }
        Ok(())
    }
}

fn internal(va: Va, message: String) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        code: DiagCode::Internal,
        va: Some(va),
        message: Cow::Owned(message),
    }
}

fn verify_error(va: Va, message: String) -> Diagnostic {
    internal(va, message)
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(text) = payload.downcast_ref::<&str>() {
        text
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text
    } else {
        "(no message)"
    }
}
