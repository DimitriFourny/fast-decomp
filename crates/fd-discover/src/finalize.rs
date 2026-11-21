//! Turns the driver's working state into the immutable [`Program`].

use std::borrow::Cow;

use fd_core::{DiagCode, Diagnostic, Severity, Va};
use fd_image::SymbolKind;
use rayon::prelude::*;

use crate::code::NONE;
use crate::data::{Diag, IMPORT_TAG, Kind, flag};
use std::time::Instant;

use crate::driver::{Driver, Evidence, Func, Timings};
use crate::isa::{Cursor, Isa};
use crate::program::{CallEdge, FuncRec, Program, Source, Stats, fflag};

/// The import a function forwards to when it is nothing but a jump through an import slot.
fn thunk_import(func: &Func) -> u32 {
    match func.data.blocks.as_slice() {
        [block] if block.kind() == Kind::TailCall && block.start == func.entry => match block.payload {
            NONE => NONE,
            tagged if tagged & IMPORT_TAG != 0 && func.data.calls.is_empty() => tagged & !IMPORT_TAG,
            _ => NONE,
        },
        _ => NONE,
    }
}

impl<I: Isa> Driver<'_, I> {
    pub fn finish(mut self) -> (Program, Timings) {
        depth_dump(&self);
        let start = Instant::now();
        let [in_functions, padding, data_bytes, unreached, unreachable, unexplained] = self.coverage();
        self.timings.add("coverage", start.elapsed().as_secs_f64());
        let start = Instant::now();
        let mut timings = std::mem::take(&mut self.timings);
        let ctx = &self.ctx;
        let image = ctx.image;
        // An entry where nothing decodes is no function: it is reported and left out.
        let mut order = Vec::new();
        for (id, func) in self.funcs.iter().enumerate().filter(|(_, f)| f.alive) {
            if func.data.blocks.is_empty() {
                self.diags.push(Diag {
                    code: DiagCode::InvalidInstruction,
                    at: func.entry,
                    what: "nothing decodes at an address that evidence says starts a function",
                });
            } else {
                order.push(id as u32);
            }
        }
        order.sort_unstable_by_key(|&id| self.funcs[id as usize].entry);
        let funcs: Vec<&Func> = order.iter().map(|&id| &self.funcs[id as usize]).collect();
        let entries: Vec<u32> = funcs.iter().map(|f| f.entry).collect();
        let id_of = |entry: u32| entries.binary_search(&entry).ok().map(|i| i as u32);
        let thunks: Vec<u32> = funcs.par_iter().map(|f| thunk_import(f)).collect();

        let mut stats = Stats {
            functions: funcs.len(),
            explorations: self.work.explorations,
            instructions_decoded: self.work.instructions_decoded,
            merged_fragments: self.work.merged_fragments,
            interior_calls: self.work.interior_calls,
            rejected_candidates: self.work.rejected_candidates,
            code_bytes: ctx.space.total_bytes(),
            bytes_in_functions: in_functions,
            bytes_padding: padding,
            bytes_data: data_bytes,
            bytes_unreached: unreached,
            bytes_unreachable: unreachable,
            bytes_unexplained: unexplained,
            ..Stats::default()
        };
        let explained = in_functions + padding + data_bytes + unreached + unreachable + unexplained;
        stats.bytes_linker_stubs = stats.code_bytes.saturating_sub(explained);

        // Per function, in parallel: outgoing call-graph edges and import sites.
        type Outgoing = (Vec<CallEdge>, Vec<(u32, u32)>);
        let per_func: Vec<Outgoing> = funcs
            .par_iter()
            .map(|f| {
                let mut edges = Vec::new();
                let mut sites = f.data.import_jumps.clone();
                for call in &f.data.calls {
                    if let Some(import) = call.import() {
                        sites.push((call.va, import));
                    } else if let Some(callee) = call.direct().and_then(id_of) {
                        edges.push(CallEdge::new(callee, false));
                        if thunks[callee as usize] != NONE {
                            sites.push((call.va, thunks[callee as usize]));
                        }
                    }
                }
                for block in &f.data.blocks {
                    if let Some(callee) = block.exit_target().and_then(id_of) {
                        edges.push(CallEdge::new(callee, true));
                    }
                }
                edges.sort_unstable();
                edges.dedup();
                sites.sort_unstable();
                (edges, sites)
            })
            .collect();

        let total_blocks: usize = funcs.iter().map(|f| f.data.blocks.len()).sum();
        let total_calls: usize = funcs.iter().map(|f| f.data.calls.len()).sum();
        let mut program = Program {
            image_base: ctx.space.base,
            funcs: Vec::with_capacity(funcs.len()),
            blocks: Vec::with_capacity(total_blocks),
            calls: Vec::with_capacity(total_calls),
            tables: Vec::new(),
            table_targets: Vec::new(),
            names: String::new(),
            callee_start: Vec::with_capacity(funcs.len() + 1),
            callees: Vec::new(),
            caller_start: Vec::new(),
            callers: Vec::new(),
            import_sites: Vec::new(),
            diagnostics: Vec::new(),
            stats: Stats::default(),
        };
        let mut callers_of = vec![0u32; funcs.len() + 1];
        for (index, f) in funcs.iter().enumerate() {
            let data = &f.data;
            let name = image
                .symbols_at(ctx.space.va(f.entry))
                .find(|s| s.kind != SymbolKind::Object && !s.name.is_empty())
                .map_or((0, 0), |symbol| {
                    let start = program.names.len() as u32;
                    program.names.push_str(symbol.name);
                    (start, symbol.name.len() as u32)
                });
            let mut flags = 0;
            let mut set = |on: bool, bit: u16| flags |= if on { bit } else { 0 };
            set(ctx.noreturn.contains(&f.entry), fflag::NORETURN);
            set(data.flags & flag::INVALID != 0, fflag::INVALID);
            set(data.flags & flag::UNKNOWN != 0, fflag::UNKNOWN);
            set(data.flags & flag::UNRESOLVED != 0, fflag::UNRESOLVED);
            set(data.flags & flag::DANGLING != 0, fflag::DANGLING);
            set(data.flags & flag::TRUNCATED_TABLE != 0, fflag::TRUNCATED_TABLE);
            set(f.overlap, fflag::OVERLAP);
            set(f.evidence == Evidence::Strong, fflag::STRONG);
            program.funcs.push(FuncRec {
                entry: f.entry,
                blocks: program.blocks.len() as u32,
                calls: program.calls.len() as u32,
                tables: program.tables.len() as u32,
                targets: program.table_targets.len() as u32,
                name,
                source: f.source,
                stage: f.stage,
                flags,
                thunk: thunks[index],
                insns: data.insns,
            });
            program.blocks.extend_from_slice(&data.blocks);
            program.calls.extend_from_slice(&data.calls);
            program.tables.extend_from_slice(&data.tables);
            program.table_targets.extend_from_slice(&data.table_targets);
            let (edges, sites) = &per_func[index];
            program.callee_start.push(program.callees.len() as u32);
            program.callees.extend_from_slice(edges);
            program.import_sites.extend_from_slice(sites);
            for edge in edges {
                callers_of[edge.function().index() + 1] += 1;
            }

            stats.by_source[f.source as usize] += 1;
            stats.noreturn_functions += usize::from(flags & fflag::NORETURN != 0);
            stats.import_thunks += usize::from(thunks[index] != NONE);
            stats.instructions += u64::from(data.insns);
            stats.call_sites += data.calls.len() as u64;
            stats.jump_tables += data.tables.len() as u64;
            stats.jump_tables_unproven += data.tables.iter().filter(|t| t.truncated).count() as u64;
            stats.unresolved_table_like += u64::from(data.unresolved_table_like);
            stats.unresolved_other += u64::from(data.unresolved_other);
            stats.import_tail_jumps += data.import_jumps.len() as u64;
            stats.indirect_tail_calls += u64::from(data.indirect_tail_calls);
            stats.calls_cut += u64::from(data.calls_cut);
            for &(_, depth) in &data.exit_depths {
                stats.exits_depth_unknown += u64::from(depth == crate::depth::UNKNOWN);
                stats.exits_on_frame += u64::from(depth != crate::depth::UNKNOWN && depth != 0);
            }
            for block in &data.blocks {
                stats.invalid_blocks += u64::from(block.kind() == Kind::Invalid);
                stats.unknown_blocks += u64::from(block.kind() == Kind::Unknown);
            }
            for d in &data.diags {
                program.diagnostics.push(diagnostic(d.code, Some(ctx.space.va(d.at)), d.what));
            }
        }
        program.callee_start.push(program.callees.len() as u32);
        program.import_sites.sort_unstable();
        program.import_sites.dedup_by_key(|s| s.0);
        stats.blocks = program.blocks.len() as u64;
        stats.import_sites = program.import_sites.len() as u64;

        // Reverse edges by counting sort: callers come out in increasing id order.
        for i in 1..callers_of.len() {
            callers_of[i] += callers_of[i - 1];
        }
        program.caller_start = callers_of.clone();
        program.callers = vec![CallEdge(0); program.callees.len()];
        for caller in 0..funcs.len() {
            let (start, end) =
                (program.callee_start[caller] as usize, program.callee_start[caller + 1] as usize);
            for at in start..end {
                let edge = program.callees[at];
                let slot = &mut callers_of[edge.function().index()];
                program.callers[*slot as usize] = CallEdge::new(caller as u32, edge.is_tail());
                *slot += 1;
            }
        }
        // A function known only as a call target whose callers were all cut away again.
        for (index, func) in program.funcs.iter_mut().enumerate() {
            let callers = program.caller_start[index + 1] - program.caller_start[index];
            if func.source == Source::CallTarget && callers == 0 {
                func.flags |= fflag::ORPHAN;
            }
        }

        for d in &self.diags {
            let va = (d.at != NONE).then(|| ctx.space.va(d.at));
            program.diagnostics.push(diagnostic(d.code, va, d.what));
        }
        program.diagnostics.sort_by_key(|d| (d.va, d.code));
        program.stats = stats;
        timings.add("build program", start.elapsed().as_secs_f64());
        (program, timings)
    }
}

fn diagnostic(code: DiagCode, va: Option<u64>, what: &'static str) -> Diagnostic {
    let severity = match code {
        DiagCode::Heuristic => Severity::Note,
        _ => Severity::Warning,
    };
    Diagnostic { severity, code, va: va.map(Va), message: Cow::Borrowed(what) }
}

/// Temporary investigation dump (FD_DEPTH_DUMP): one line per exit.
pub(crate) fn depth_dump<I: Isa>(d: &Driver<'_, I>) {
    use std::fmt::Write;
    if std::env::var_os("FD_DEPTH_DUMP").is_none() {
        return;
    }
    let ctx = &d.ctx;
    let mut jumpers: std::collections::HashMap<u32, Vec<u32>> = Default::default();
    for f in d.funcs.iter().filter(|f| f.alive) {
        for b in &f.data.blocks {
            if let Some(t) = b.exit_target() {
                let v = jumpers.entry(t).or_default();
                if !v.contains(&f.entry) {
                    v.push(f.entry);
                }
            }
        }
    }
    let mut out = String::new();
    for f in d.funcs.iter().filter(|f| f.alive) {
        let fl = f.data.flags;
        for &(start, depth) in &f.data.exit_depths {
            let Some(i) = f.data.block_at(start) else { continue };
            let b = f.data.blocks[i];
            let target = b.exit_target().unwrap_or(NONE);
            let (tev, tsrc, tuf, tn) = match d.by_entry.get(&target).map(|&id| &d.funcs[id as usize]) {
                Some(t) if t.alive => (
                    format!("{:?}", t.evidence),
                    format!("{:?}", t.source),
                    t.data.flags & flag::UNDERFLOW != 0,
                    jumpers.get(&target).map_or(0, |v| v.len()),
                ),
                _ => ("-".into(), "-".into(), false, 0),
            };
            let after = match f.data.calls_of(i).last() {
                Some(call) => {
                    let bytes = ctx.space.bytes_from(call.va).unwrap_or(&[]);
                    let len = I::cursor(bytes, ctx.space.va(call.va)).step().len;
                    let tail = bytes.get(len as usize..(b.end() - call.va) as usize).unwrap_or(&[]);
                    let mut h = String::from("c:");
                    for x in tail {
                        let _ = write!(h, "{x:02x}");
                    }
                    h
                }
                None => "nocall".into(),
            };
            let _ = writeln!(
                out,
                "exit\t{:x}\t{:x}\t{:?}\t{}\t{:x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                ctx.space.va(f.entry),
                ctx.space.va(start),
                b.kind(),
                if depth == crate::depth::UNKNOWN { "?".to_string() } else { depth.to_string() },
                if target == NONE { 0 } else { ctx.space.va(target) },
                tev,
                tsrc,
                tuf,
                tn,
                b.payload,
                fl & flag::UNDERFLOW != 0,
                after,
            );
        }
        if fl & flag::UNDERFLOW != 0 {
            let _ = writeln!(out, "uf\t{:x}\t{:?}\t{:?}", ctx.space.va(f.entry), f.evidence, f.source);
        }
    }
    eprint!("{out}");
}
