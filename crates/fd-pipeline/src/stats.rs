//! Statistics of one function and of a whole run, printable as a table and as JSON.

use std::fmt::Write;
use std::time::Duration;

use fd_structure::Metrics;
use fd_x86::{LiftStats, Mnemonic};

use crate::json::JsonWriter;

/// The per-function stages, in pipeline order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// Materialising the `FuncGraph` from the program.
    Graph,
    Lift,
    /// SSA construction and simplification (`fd_opt::optimize`).
    Optimize,
    /// `fd_analysis::analyze`: the stack frame and re-simplification.
    Analyze,
    /// `Cfg`, `DomTree` and `structure`.
    Structure,
    /// Writing the text: the header and `fd_emit::emit`.
    Emit,
    /// The checkers of `--verify` (all of them together).
    Verify,
}

impl Stage {
    pub const ALL: [Stage; 7] = [
        Stage::Graph,
        Stage::Lift,
        Stage::Optimize,
        Stage::Analyze,
        Stage::Structure,
        Stage::Emit,
        Stage::Verify,
    ];
    pub const COUNT: usize = Stage::ALL.len();

    pub fn name(self) -> &'static str {
        match self {
            Stage::Graph => "graph",
            Stage::Lift => "lift",
            Stage::Optimize => "optimize",
            Stage::Analyze => "analyze",
            Stage::Structure => "structure",
            Stage::Emit => "emit",
            Stage::Verify => "verify",
        }
    }
}

/// How the processing of one function ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, PartialOrd, Ord, Hash)]
pub enum State {
    /// Every stage ran.
    #[default]
    Ok,
    /// Larger than `Options::max_function_insts`: not processed.
    SizeCutoff,
    /// A `--verify` checker failed (the function's diagnostics say which).
    VerifyFailed,
    /// A stage panicked or a stage's input contract was broken: a bug.
    InternalError,
}

impl State {
    pub const ALL: [State; 4] = [State::Ok, State::SizeCutoff, State::VerifyFailed, State::InternalError];

    pub fn name(self) -> &'static str {
        match self {
            State::Ok => "ok",
            State::SizeCutoff => "size-cutoff",
            State::VerifyFailed => "verify-failed",
            State::InternalError => "internal-error",
        }
    }
}

/// What the pipeline measured on one function.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FuncStats {
    pub blocks: u32,
    /// Indirect jumps discovery left unresolved (`BlockEnd::IndirectJump`).
    pub unresolved_jumps: u32,
    /// Blocks that end in undecodable bytes or where control could not be followed.
    pub unknown_ends: u32,
    /// Jump tables whose bound is a heuristic.
    pub unproven_tables: u32,
    pub lift: LiftStats,
    /// IR instructions after SSA construction and after simplification.
    pub ssa_insts: u32,
    pub opt_insts: u32,
    pub opt_blocks: u32,
    /// Live IR instructions after the analysis.
    pub analyzed_insts: u32,
    /// The premises the stack analysis relied on (printed in the header).
    pub premises: fd_analysis::stack::Premises,
    pub structure: Metrics,
    /// Direct callees outside the function's call-graph component whose summary was
    /// available, and those whose summary was missing (a scheduling bug: always 0 in a run).
    pub summaries_seen: u32,
    pub summaries_missing: u32,
    /// Direct callees in the same component (recursion): their summary is unknown by design.
    pub recursive_callees: u32,
    /// Nanoseconds spent per [`Stage`].
    pub nanos: [u64; Stage::COUNT],
}

impl FuncStats {
    pub fn add_time(&mut self, stage: Stage, time: Duration) {
        self.nanos[stage as usize] += time.as_nanos() as u64;
    }
}

/// Totals of a run. Every counter is a sum over functions, so it does not depend on the
/// scheduling; times do.
#[derive(Clone, Debug, Default)]
pub struct RunStats {
    pub functions: u64,
    /// Functions per [`State`].
    pub states: [u64; 4],
    pub code_bytes: u64,
    pub blocks: u64,
    pub machine_insts: u64,
    pub insts_exact: u64,
    pub insts_intrinsic: u64,
    pub insts_unknown: u64,
    pub lifted_insts: u64,
    pub ssa_insts: u64,
    pub opt_insts: u64,
    pub analyzed_insts: u64,
    pub unresolved_jumps: u64,
    pub unknown_ends: u64,
    pub unproven_tables: u64,
    pub structure: Metrics,
    pub summaries_seen: u64,
    pub summaries_missing: u64,
    pub recursive_callees: u64,
    /// Unlifted machine instructions per mnemonic, most frequent first (ties by name).
    pub unlifted: Vec<(String, u64)>,
    /// Thread time per [`Stage`], summed over workers.
    pub stage_nanos: [u64; Stage::COUNT],
    /// Phases outside the per-function work, in wall time.
    pub load: Duration,
    pub discover: Duration,
    /// Building the component graph.
    pub schedule: Duration,
    /// Thread time spent in the driver around the stages: catching panics, publishing results,
    /// the sink, the ready queue.
    pub driver_nanos: u64,
    /// Thread time of the longest chain of call-graph components, each counted as its slowest
    /// member with all its stages: about the least time the parallel phase can take with any
    /// number of threads.
    pub critical_path: u64,
    /// Writing the index files and merging the output at the end, wall time.
    pub finish: Duration,
    /// Wall time of the parallel phase.
    pub wall: Duration,
    /// CPU time of the process during the parallel phase, if the system reports it.
    pub cpu: Option<Duration>,
    /// Peak resident set size of the process so far, if the system reports it.
    pub peak_rss: Option<u64>,
    pub threads: usize,
    /// Bytes written by the sink.
    pub output_bytes: u64,
}

impl RunStats {
    pub fn add_function(&mut self, stats: &FuncStats, state: State, code_bytes: u64) {
        self.functions += 1;
        self.states[state as usize] += 1;
        self.code_bytes += code_bytes;
        self.blocks += u64::from(stats.blocks);
        self.machine_insts += u64::from(stats.lift.machine_insts);
        self.insts_exact += u64::from(stats.lift.exact);
        self.insts_intrinsic += u64::from(stats.lift.intrinsic);
        self.insts_unknown += u64::from(stats.lift.unknown);
        self.lifted_insts += u64::from(stats.lift.ir_insts);
        self.ssa_insts += u64::from(stats.ssa_insts);
        self.opt_insts += u64::from(stats.opt_insts);
        self.analyzed_insts += u64::from(stats.analyzed_insts);
        self.unresolved_jumps += u64::from(stats.unresolved_jumps);
        self.unknown_ends += u64::from(stats.unknown_ends);
        self.unproven_tables += u64::from(stats.unproven_tables);
        self.structure.add(&stats.structure);
        self.summaries_seen += u64::from(stats.summaries_seen);
        self.summaries_missing += u64::from(stats.summaries_missing);
        self.recursive_callees += u64::from(stats.recursive_callees);
        for (total, &nanos) in self.stage_nanos.iter_mut().zip(&stats.nanos) {
            *total += nanos;
        }
    }

    /// Merges per-worker unlifted counts (`(mnemonic, count)` lists, any order).
    pub fn set_unlifted(&mut self, counts: &[(Mnemonic, u32)]) {
        let mut merged: Vec<(Mnemonic, u64)> = Vec::new();
        let mut sorted: Vec<(Mnemonic, u32)> = counts.to_vec();
        sorted.sort_unstable_by_key(|&(m, _)| m as u32);
        for (mnemonic, count) in sorted {
            match merged.last_mut() {
                Some((last, total)) if *last == mnemonic => *total += u64::from(count),
                _ => merged.push((mnemonic, u64::from(count))),
            }
        }
        let mut named: Vec<(String, u64)> =
            merged.into_iter().map(|(m, n)| (format!("{m:?}").to_lowercase(), n)).collect();
        named.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.unlifted = named;
    }

    pub fn internal_errors(&self) -> u64 {
        self.states[State::InternalError as usize]
    }

    pub fn verify_failures(&self) -> u64 {
        self.states[State::VerifyFailed as usize]
    }

    fn stage_seconds(&self) -> f64 {
        self.stage_nanos.iter().sum::<u64>() as f64 / 1e9
    }

    /// Functions per second of wall time of the parallel phase.
    pub fn functions_per_second(&self) -> f64 {
        self.functions as f64 / self.wall.as_secs_f64().max(1e-9)
    }

    /// Machine instructions per second of wall time of the parallel phase.
    pub fn insts_per_second(&self) -> f64 {
        self.machine_insts as f64 / self.wall.as_secs_f64().max(1e-9)
    }

    /// The human-readable report.
    pub fn table(&self) -> String {
        let mut s = String::new();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let _ = writeln!(
            s,
            "functions {}  (ok {}, size-cutoff {}, verify-failed {}, internal-error {})",
            self.functions, self.states[0], self.states[1], self.states[2], self.states[3]
        );
        let _ = writeln!(
            s,
            "code {} bytes, {} blocks, {} machine instructions ({} exact, {} intrinsic, {} unknown)",
            self.code_bytes,
            self.blocks,
            self.machine_insts,
            self.insts_exact,
            self.insts_intrinsic,
            self.insts_unknown
        );
        let per = |n: u64| n as f64 / self.machine_insts.max(1) as f64;
        let _ = writeln!(
            s,
            "IR instructions: {} lifted ({:.2}/insn), {} SSA ({:.2}), {} optimized ({:.2}), {} analyzed ({:.2})",
            self.lifted_insts,
            per(self.lifted_insts),
            self.ssa_insts,
            per(self.ssa_insts),
            self.opt_insts,
            per(self.opt_insts),
            self.analyzed_insts,
            per(self.analyzed_insts)
        );
        let _ = writeln!(s, "\nphase                 wall ms");
        let _ = writeln!(s, "load               {:>10.1}", ms(self.load));
        let _ = writeln!(s, "discover           {:>10.1}", ms(self.discover));
        let _ = writeln!(s, "schedule           {:>10.1}", ms(self.schedule));
        let _ = writeln!(s, "functions          {:>10.1}   ({} threads)", ms(self.wall), self.threads);
        let _ = writeln!(s, "finish             {:>10.1}", ms(self.finish));
        let total = self.stage_seconds() + self.driver_nanos as f64 / 1e9;
        let _ = writeln!(s, "\nstage          thread ms   share");
        for stage in Stage::ALL {
            let nanos = self.stage_nanos[stage as usize];
            let _ = writeln!(
                s,
                "{:<12} {:>11.1} {:>6.1}%",
                stage.name(),
                nanos as f64 / 1e6,
                100.0 * nanos as f64 / 1e9 / total.max(1e-9)
            );
        }
        let _ = writeln!(
            s,
            "{:<12} {:>11.1} {:>6.1}%",
            "driver",
            self.driver_nanos as f64 / 1e6,
            100.0 * self.driver_nanos as f64 / 1e9 / total.max(1e-9)
        );
        let _ = writeln!(
            s,
            "critical path {:.1} ms (longest call chain, each function with all its stages)",
            self.critical_path as f64 / 1e6
        );
        if let Some(cpu) = self.cpu {
            let _ = writeln!(s, "process CPU time during the function phase: {:.1} ms", ms(cpu));
        }
        let _ = writeln!(
            s,
            "\n{:.0} functions/s, {:.2} M machine instructions/s",
            self.functions_per_second(),
            self.insts_per_second() / 1e6
        );
        match self.peak_rss {
            Some(rss) => {
                let _ = writeln!(s, "peak RSS {:.1} MB", rss as f64 / 1e6);
            }
            None => s.push_str("peak RSS unknown\n"),
        }
        if self.output_bytes > 0 {
            let _ = writeln!(s, "output {} bytes", self.output_bytes);
        }
        let m = &self.structure;
        let _ = writeln!(
            s,
            "\nnot understood: {} unlifted instructions, {} unresolved indirect jumps, {} unknown block ends, \
             {} unproven jump tables, {} gotos ({} C gotos), {} labels, {} internal errors, {} verify failures",
            self.insts_unknown,
            self.unresolved_jumps,
            self.unknown_ends,
            self.unproven_tables,
            m.gotos,
            m.c_gotos(),
            m.labels,
            self.internal_errors(),
            self.verify_failures()
        );
        if !self.unlifted.is_empty() {
            let top: Vec<String> = self.unlifted.iter().take(20).map(|(m, n)| format!("{m} {n}")).collect();
            let _ = writeln!(s, "unlifted by mnemonic: {}", top.join(", "));
        }
        let _ = writeln!(
            s,
            "structure: {} ifs, {} switches, {} loops ({} while, {} do-while), {} short-circuit conditions",
            m.ifs,
            m.switches,
            m.loops_endless + m.loops_while + m.loops_do_while,
            m.loops_while,
            m.loops_do_while,
            m.short_circuit_conditions
        );
        let _ = writeln!(
            s,
            "callee summaries: {} seen, {} missing, {} recursive",
            self.summaries_seen, self.summaries_missing, self.recursive_callees
        );
        s
    }

    /// The same as JSON (one object).
    pub fn json(&self, file: &str) -> String {
        let mut j = JsonWriter::new();
        let secs = |d: Duration| d.as_secs_f64();
        j.begin_object();
        j.str_field("file", file);
        j.u64_field("functions", self.functions);
        j.object_field("states");
        for state in State::ALL {
            j.u64_field(state.name(), self.states[state as usize]);
        }
        j.end_object();
        j.u64_field("code_bytes", self.code_bytes);
        j.u64_field("blocks", self.blocks);
        j.u64_field("machine_insts", self.machine_insts);
        j.u64_field("insts_exact", self.insts_exact);
        j.u64_field("insts_intrinsic", self.insts_intrinsic);
        j.u64_field("insts_unknown", self.insts_unknown);
        j.u64_field("lifted_insts", self.lifted_insts);
        j.u64_field("ssa_insts", self.ssa_insts);
        j.u64_field("opt_insts", self.opt_insts);
        j.u64_field("analyzed_insts", self.analyzed_insts);
        j.u64_field("threads", self.threads as u64);
        j.object_field("wall_seconds");
        j.f64_field("load", secs(self.load), 6);
        j.f64_field("discover", secs(self.discover), 6);
        j.f64_field("schedule", secs(self.schedule), 6);
        j.f64_field("functions", secs(self.wall), 6);
        j.f64_field("finish", secs(self.finish), 6);
        j.f64_field("total", secs(self.load + self.discover + self.schedule + self.wall + self.finish), 6);
        j.end_object();
        j.object_field("thread_seconds");
        for stage in Stage::ALL {
            j.f64_field(stage.name(), self.stage_nanos[stage as usize] as f64 / 1e9, 6);
        }
        j.f64_field("driver", self.driver_nanos as f64 / 1e9, 6);
        j.f64_field("critical_path", self.critical_path as f64 / 1e9, 6);
        j.end_object();
        match self.cpu {
            Some(cpu) => j.f64_field("cpu_seconds", secs(cpu), 6),
            None => j.null_field("cpu_seconds"),
        }
        j.f64_field("functions_per_second", self.functions_per_second(), 1);
        j.f64_field("insts_per_second", self.insts_per_second(), 1);
        match self.peak_rss {
            Some(rss) => j.u64_field("peak_rss_bytes", rss),
            None => j.null_field("peak_rss_bytes"),
        }
        j.u64_field("output_bytes", self.output_bytes);
        let m = &self.structure;
        j.object_field("not_understood");
        j.u64_field("unlifted_insts", self.insts_unknown);
        j.u64_field("unresolved_jumps", self.unresolved_jumps);
        j.u64_field("unknown_block_ends", self.unknown_ends);
        j.u64_field("unproven_tables", self.unproven_tables);
        j.u64_field("gotos", u64::from(m.gotos));
        j.u64_field("c_gotos", u64::from(m.c_gotos()));
        j.u64_field("labels", u64::from(m.labels));
        j.u64_field("internal_errors", self.internal_errors());
        j.u64_field("verify_failures", self.verify_failures());
        j.object_field("unlifted_by_mnemonic");
        for (mnemonic, count) in &self.unlifted {
            j.u64_field(mnemonic, *count);
        }
        j.end_object();
        j.end_object();
        j.object_field("structure");
        j.u64_field("ifs", u64::from(m.ifs));
        j.u64_field("switches", u64::from(m.switches));
        j.u64_field("loops", u64::from(m.loops_endless + m.loops_while + m.loops_do_while));
        j.u64_field("short_circuit_conditions", u64::from(m.short_circuit_conditions));
        j.end_object();
        j.object_field("summaries");
        j.u64_field("seen", self.summaries_seen);
        j.u64_field("missing", self.summaries_missing);
        j.u64_field("recursive", self.recursive_callees);
        j.end_object();
        j.end_object();
        j.finish()
    }
}
