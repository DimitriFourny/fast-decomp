//! A resident session (`docs/SERVE.md`): the whole program analysed once, then any function's
//! text printed on demand, identical to what a full export writes for it, and kept identical
//! when the project changes.
//!
//! A function's exported text is a function of the function itself and of a few inputs the
//! whole program decides: its callees' summaries (and the tail cycles' rounds), its callees'
//! anchors, return and kind demand, the class flow's values, the virtual calls' arguments, the
//! project pass's tags, and the virtual callers' header lines. The first run keeps those
//! inputs (`run::Kept`: about 200 bytes per function plus the anchor records), not the texts
//! (about 1 GB on Godot); printing a function processes it again with them (milliseconds).
//! Of those inputs only the anchors and the project pass's tags depend on the project: they are
//! solved again from the kept anchor records whenever the project changes (`solve_anchors`).

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use fd_analysis::types::Tag;
use fd_discover::FuncId;
use fd_project::ctype::RecordId;

use crate::data::DataCtx;
use crate::project::AnchorRecord;
use crate::run::{Kept, RunOptions};
use crate::schedule::Pass;
use crate::session::{Error, Options, Session};
use crate::sink::{Entry, Sink};
use crate::stats::RunStats;
use crate::worker::{AnchorList, Callees, Demand, FuncOutput, TextOptions, Work, Worker};

/// The 64-bit hash of a text (FNV-1a: deterministic, no dependency).
pub(crate) fn text_hash(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in text.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A sink that keeps only each function's text hash (the run's last text, the virtual callers'
/// lines apart: they are hashed once they are known).
struct HashSink {
    texts: Vec<AtomicU64>,
    lines: Vec<AtomicU64>,
}

impl Sink for HashSink {
    fn start(&mut self, _: &Session, _: &[FuncId], _: usize) -> io::Result<()> {
        Ok(())
    }

    fn function(&self, _: usize, entry: &Entry<'_>, text: &str) -> io::Result<()> {
        self.texts[entry.id.index()].store(text_hash(text), Ordering::Relaxed);
        Ok(())
    }

    fn replace(&self, worker: usize, entry: &Entry<'_>, text: &str, _: u64) -> io::Result<()> {
        self.function(worker, entry, text)
    }

    fn takes_types(&self) -> bool {
        false
    }

    fn annotate(&mut self, _: &Session, entry: &Entry<'_>, lines: &str) -> io::Result<()> {
        self.lines[entry.id.index()].store(text_hash(lines), Ordering::Relaxed);
        Ok(())
    }

    fn finish(&mut self, _: &Session, _: &[Entry<'_>], _: &[(FuncId, fd_core::Diagnostic)]) -> io::Result<u64> {
        Ok(0)
    }
}

/// One function's text as a full export writes it, with the worker's output it came from (the
/// facts of `decompile --json`).
pub struct Rendered<'w> {
    pub output: FuncOutput<'w>,
    /// The export's text: the worker's, with the virtual callers' header lines.
    pub text: String,
}

/// How long opening took, by part.
#[derive(Clone, Debug, Default)]
pub struct OpenStats {
    pub run: RunStats,
    /// Opening, discovery and the full run, wall time.
    pub total: Duration,
    /// Solving the anchors after the run.
    pub anchors: Duration,
    /// Bytes of the anchor records kept.
    pub record_bytes: u64,
}

/// What a project change did to the session.
#[derive(Clone, Debug, Default)]
pub struct Update {
    /// The generation after the change.
    pub generation: u64,
    /// Functions whose text may have changed (confirmed by `changes_since`).
    pub affected: usize,
    /// Wall time of the update.
    pub time: Duration,
    /// The parts recomputed: `names`, `class types`, `anchors`.
    pub recomputed: Vec<&'static str>,
}

/// A session that has run the whole program once and prints any function from memory.
pub struct Resident {
    session: Session,
    kept: Kept,
    /// Per function, the anchors it publishes for its callers (solved from the records).
    anchors: Vec<OnceLock<AnchorList>>,
    /// Per function, the tags the project's pass prints it with (sorted by function).
    user_tags: Vec<(FuncId, Vec<(Tag, RecordId)>)>,
    /// Per function: the hash of its text as last confirmed, the generation in which it last
    /// changed, and the generation since which it may have changed (0: it has not).
    hashes: Vec<AtomicU64>,
    changed: Vec<AtomicU64>,
    dirty: Vec<AtomicU64>,
    generation: u64,
    /// One worker per pool thread (confirmations run in parallel), and one for the caller.
    workers: Vec<Mutex<Worker>>,
    open_stats: OpenStats,
}

impl Resident {
    /// Opens `path` and analyses the whole program (the work of an export, without writing it).
    pub fn open(path: impl AsRef<Path>, options: &Options) -> Result<Resident, Error> {
        let clock = Instant::now();
        let options = Options { keep_names: true, ..options.clone() };
        let session = crate::open(path, &options)?;
        let n = session.program().num_functions();
        let mut sink = HashSink {
            texts: (0..n).map(|_| AtomicU64::new(0)).collect(),
            lines: (0..n).map(|_| AtomicU64::new(0)).collect(),
        };
        let (run, kept) = session
            .run_kept(&RunOptions::default(), &mut sink, true)
            .map_err(|e| Error::ThreadPool(format!("the whole-program run failed: {e}")))?;
        let kept = kept.ok_or_else(|| Error::ThreadPool("the run kept nothing".to_string()))?;
        let hashes = (0..n)
            .map(|f| {
                let lines = sink.lines[f].load(Ordering::Relaxed);
                AtomicU64::new(combine(sink.texts[f].load(Ordering::Relaxed), lines))
            })
            .collect();
        let workers = (0..session.threads().max(1)).map(|_| Mutex::new(Worker::new())).collect();
        let mut resident = Resident {
            session,
            kept,
            anchors: Vec::new(),
            user_tags: Vec::new(),
            hashes,
            changed: (0..n).map(|_| AtomicU64::new(0)).collect(),
            dirty: (0..n).map(|_| AtomicU64::new(0)).collect(),
            generation: 0,
            workers,
            open_stats: OpenStats { run, ..OpenStats::default() },
        };
        let solve = Instant::now();
        resident.solve_anchors();
        resident.open_stats.anchors = solve.elapsed();
        resident.open_stats.record_bytes = resident.record_bytes();
        resident.open_stats.total = clock.elapsed();
        Ok(resident)
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn open_stats(&self) -> &OpenStats {
        &self.open_stats
    }

    /// The current generation: it grows by one with every project change.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn record_bytes(&self) -> u64 {
        let first: usize = self.kept.anchor_records.iter().filter_map(OnceLock::get).map(AnchorRecord::bytes).sum();
        let last: usize = self.kept.text_records.iter().flatten().map(AnchorRecord::bytes).sum();
        (first + last) as u64
    }

    /// The anchor record of `f`'s last text before the project's pass.
    fn text_record(&self, f: usize) -> Option<&AnchorRecord> {
        match self.kept.text_records.get(f) {
            Some(Some(r)) => Some(r),
            _ if self.kept.same_record.get(f).copied().unwrap_or(false) => self.kept.anchor_records.get(f)?.get(),
            _ => None,
        }
    }

    /// The anchors of every function (in the run's order: dependencies first) and the project
    /// pass's tags, from the kept records and the current project: what the run computes, by
    /// the same function (`project::anchor_views`).
    fn solve_anchors(&mut self) {
        let n = self.session.program().num_functions();
        self.anchors = (0..n).map(|_| OnceLock::new()).collect();
        self.user_tags.clear();
        let Some(bound) = self.session.project().filter(|b| b.record_count > 0) else { return };
        let schedule = &self.kept.schedule;
        let program = self.session.program();
        let classes = self.session.user_classes();
        let mut callees: Vec<(Tag, RecordId)> = Vec::new();
        let (mut out, mut conflicts, mut published) = (Vec::new(), Vec::new(), Vec::new());
        let gather = |f: FuncId, anchors: &[OnceLock<AnchorList>], into: &mut Vec<(Tag, RecordId)>| {
            into.clear();
            let component = schedule.component_of(f);
            for edge in program.callees(f) {
                let g = edge.function();
                if component.is_some() && schedule.component_of(g) == component {
                    continue;
                }
                if let Some(list) = anchors.get(g.index()).and_then(OnceLock::get) {
                    into.extend_from_slice(list);
                }
            }
            into.sort_unstable();
            into.dedup_by_key(|e| e.0);
        };
        for u in 0..schedule.num_units() as u32 {
            for &f in schedule.unit_members(u) {
                let Some(record) = self.kept.anchor_records[f.index()].get() else { continue };
                gather(f, &self.anchors, &mut callees);
                let input = crate::project::AnchorInput { id: f, record, extra: &[], callees: &callees, classes };
                crate::project::anchor_views(bound, &input, &mut out, &mut conflicts, &mut published);
                let _ = self.anchors[f.index()].set(published.clone().into_boxed_slice());
            }
        }
        // What each function's last text printed as a project's structure.
        let mut printed: Vec<Box<[(Tag, RecordId)]>> = vec![Box::default(); n];
        for (f, slot) in printed.iter_mut().enumerate() {
            let Some(record) = self.text_record(f) else { continue };
            let id = FuncId::from_u32(f as u32);
            gather(id, &self.anchors, &mut callees);
            let input = crate::project::AnchorInput { id, record, extra: &[], callees: &callees, classes };
            crate::project::anchor_views(bound, &input, &mut out, &mut conflicts, &mut published);
            *slot = published.clone().into_boxed_slice();
        }
        let views = |f: usize, each: &mut dyn FnMut(Tag)| -> bool {
            let Some(record) = self.text_record(f) else { return false };
            record.views.iter().for_each(|v| each(v.0));
            true
        };
        let tags = |f: usize, into: &mut Vec<(Tag, RecordId)>| {
            into.clear();
            into.extend_from_slice(&printed[f]);
        };
        self.user_tags = crate::run::reruns_of(&self.kept.components, n, &views, &tags);
    }

    /// The tags the project's pass prints `id` with.
    fn user_tags_of(&self, id: FuncId) -> &[(Tag, RecordId)] {
        match self.user_tags.binary_search_by_key(&id, |e| e.0) {
            Ok(at) => &self.user_tags[at].1,
            Err(_) => &[],
        }
    }

    /// Prints function `id` as a full export does, on `worker`.
    pub fn render<'w>(&self, id: FuncId, worker: &'w mut Worker, text: TextOptions) -> Rendered<'w> {
        let view = self.session.view();
        let data = DataCtx::new(&self.session, &view);
        let f = id.index();
        let (demand, flow): (Demand, &[(fd_ir::Inst, u32)]) = match self.kept.second.get(f) {
            Some(Some((demand, flow))) => (*demand, flow),
            _ => (Demand::default(), &[]),
        };
        worker.flow_values.clear();
        worker.flow_values.extend_from_slice(flow);
        worker.virtual_args.clear();
        if let Some(args) = self.kept.virtual_args.get(f) {
            worker.virtual_args.extend_from_slice(args);
        }
        worker.user_tags.clear();
        worker.user_tags.extend_from_slice(self.user_tags_of(id));
        let callees = Callees {
            schedule: &self.kept.schedule,
            summaries: &self.kept.summaries,
            rounds: Some(&self.kept.rounds),
            pass: Pass::Final,
            anchors: Some(&self.anchors),
            anchor_records: None,
        };
        let work = Work::Full { verify: None, text, demand, declarations: true };
        let output = worker.run(&self.session, id, work, Some(callees), data, &mut |_| {});
        let mut lines = String::new();
        let entry = self.session.program().function(id).entry().0;
        if self.session.class_index().roles(entry).next().is_some() {
            crate::vcalls::caller_lines(&self.session, entry, &mut lines);
        }
        let full = if lines.is_empty() {
            output.text.to_string()
        } else {
            crate::sink::with_header_lines(output.text, &lines)
        };
        if text == TextOptions::default() {
            let lines_hash = if lines.is_empty() { 0 } else { text_hash(&lines) };
            self.note_text(f, combine(text_hash(output.text), lines_hash));
        }
        Rendered { output, text: full }
    }

    /// Records the hash of `f`'s text just printed: a text that differs from the last one seen
    /// changed in the generation that made it dirty (or now, when nothing did: an invalidation
    /// the rules missed, reported on standard error).
    fn note_text(&self, f: usize, hash: u64) {
        let old = self.hashes[f].swap(hash, Ordering::Relaxed);
        let dirty = self.dirty[f].swap(0, Ordering::Relaxed);
        if old != hash {
            let at = if dirty != 0 {
                dirty
            } else {
                if self.generation > 0 {
                    eprintln!(
                        "fast-decomp: the text of {} changed although no rule invalidated it (reported as changed now)",
                        self.session.program().function(FuncId::from_u32(f as u32)).entry()
                    );
                }
                self.generation
            };
            self.changed[f].store(at, Ordering::Relaxed);
        }
    }

    /// A worker for the calling thread.
    pub fn worker(&self) -> std::sync::MutexGuard<'_, Worker> {
        let last = self.workers.len() - 1;
        self.workers[last].lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Prints the functions in `ids` in parallel (each thread its own worker), calling `each`
    /// with every text, in no particular order.
    pub fn render_many(&self, ids: &[FuncId], each: &(dyn Fn(FuncId, &Rendered<'_>) + Sync)) {
        use rayon::prelude::*;
        let threads = self.workers.len();
        self.session.pool().install(|| {
            ids.par_iter().for_each(|&id| {
                let index = rayon::current_thread_index().unwrap_or(0).min(threads - 1);
                let mut worker = self.workers[index].lock().unwrap_or_else(|e| e.into_inner());
                let rendered = self.render(id, &mut worker, TextOptions::default());
                each(id, &rendered);
            });
        });
    }

    /// The functions whose text changed after generation `token`, by id; the functions that
    /// may have changed are printed again first to confirm it.
    pub fn changes_since(&self, token: u64) -> Vec<FuncId> {
        let dirty: Vec<FuncId> = (0..self.dirty.len())
            .filter(|&f| self.dirty[f].load(Ordering::Relaxed) != 0)
            .map(|f| FuncId::from_u32(f as u32))
            .collect();
        if !dirty.is_empty() {
            self.render_many(&dirty, &|_, _| {});
        }
        (0..self.changed.len())
            .filter(|&f| self.changed[f].load(Ordering::Relaxed) > token)
            .map(|f| FuncId::from_u32(f as u32))
            .collect()
    }

    /// The state of function `f`'s last confirmed text: (hash, generation it changed in).
    pub fn text_state(&self, id: FuncId) -> (u64, u64) {
        (self.hashes[id.index()].load(Ordering::Relaxed), self.changed[id.index()].load(Ordering::Relaxed))
    }

    pub(crate) fn mark_dirty(&self, ids: impl IntoIterator<Item = FuncId>) -> usize {
        let mut count = 0;
        for id in ids {
            if let Some(cell) = self.dirty.get(id.index()) {
                cell.store(self.generation, Ordering::Relaxed);
                count += 1;
            }
        }
        count
    }
}

/// A function's text hash from the worker's text and the virtual callers' lines (0: none).
fn combine(text: u64, lines: u64) -> u64 {
    text ^ lines.rotate_left(17).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}
