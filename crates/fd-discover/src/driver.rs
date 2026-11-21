//! The whole-image driver: seeds, parallel exploration rounds, and the passes that make the
//! result consistent (function boundaries, shared code, noreturn). See `docs/DISCOVERY.md` for
//! the rules; this file is their implementation.
//!
//! Every parallel phase is a pure map over functions whose results are merged in a fixed order,
//! or a set of order-independent atomic bit operations, so the outcome does not depend on the
//! number of threads.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use fd_core::DiagCode;
use fd_image::{HintFlags, HintSource, Image, SymbolKind, Table};
use rayon::prelude::*;

use crate::Options;
use crate::code::{AddrMap, AddrSet, AtomicBits, Bits, NONE};
use crate::ctx::{Ctx, normalize_ranges};
use crate::data::{Diag, FuncData, IMPORT_TAG, Kind, flag};
use crate::explore::Explorer;
use crate::isa::{Cursor, Flow, Isa};
use crate::program::Source;

/// Consistency iterations of one `settle` before it gives up with a diagnostic. Each iteration
/// adds entries or noreturn facts, so real inputs need a handful.
const MAX_SETTLE_ITERATIONS: usize = 256;
/// Rounds of pointer-candidate and of gap scanning.
const MAX_CANDIDATE_ROUNDS: usize = 8;
/// Marks a weak entry that more than one function jumps to.
const MANY: u32 = u32::MAX - 1;

pub(crate) struct Func {
    pub entry: u32,
    pub source: Source,
    /// The evidence makes this a function start whatever jumps lead to it.
    pub strong: bool,
    pub stage: u8,
    /// False once the function was merged into another one.
    pub alive: bool,
    pub explored: bool,
    /// Its instructions overlap another function's at different boundaries; accepted as is.
    pub overlap: bool,
    pub data: FuncData,
}

#[derive(Default)]
pub(crate) struct Work {
    pub explorations: u64,
    pub instructions_decoded: u64,
    pub merged_fragments: u64,
    pub interior_calls: u64,
    pub rejected_candidates: u64,
}

pub(crate) struct Driver<'a, I: Isa> {
    pub ctx: Ctx<'a>,
    pub funcs: Vec<Func>,
    pub by_entry: AddrMap<u32>,
    pub work: Work,
    pub diags: Vec<Diag>,
    stage: u8,
    dirty: Vec<u32>,
    /// Executable addresses stored in data, sorted: evidence that an address is taken.
    pointer_targets: Vec<u32>,
    /// Executable addresses materialised by explored code.
    code_refs: AddrSet,
    /// Ranges whose unwind record names a handler: code there can be entered by the unwinder.
    handler_ranges: Vec<(u32, u32)>,
    unwind_unreliable: bool,
    /// Candidate bytes that were tried and rejected.
    junk: Bits,
    entries_changed: bool,
    weak_dirty: bool,
    shared_dirty: bool,
    /// Functions explored since the last noreturn inference.
    unchecked: Vec<u32>,
    _isa: PhantomData<I>,
}

impl<'a, I: Isa> Driver<'a, I> {
    pub fn new(image: &'a Image, options: &Options<'_>) -> Self {
        let ctx = Ctx::new(image, options.noreturn_import);
        let mut handler_ranges: Vec<(u32, u32)> = image
            .function_hints()
            .iter()
            .filter(|h| h.flags.contains(HintFlags::HANDLER) || h.flags.contains(HintFlags::LSDA))
            .filter_map(|h| Some((ctx.space.rva(h.start)?, ctx.space.rva(h.end()?)?)))
            .collect();
        normalize_ranges(&mut handler_ranges);
        let junk = Bits::new(&ctx.space);
        Driver {
            funcs: Vec::new(),
            by_entry: AddrMap::default(),
            work: Work::default(),
            diags: Vec::new(),
            stage: 1,
            dirty: Vec::new(),
            pointer_targets: Vec::new(),
            code_refs: AddrSet::default(),
            handler_ranges,
            unwind_unreliable: image.warnings().iter().any(|w| w.table == Table::Unwind),
            junk,
            entries_changed: false,
            weak_dirty: false,
            shared_dirty: false,
            unchecked: Vec::new(),
            ctx,
            _isa: PhantomData,
        }
    }

    pub fn run(&mut self, options: &Options<'_>) {
        if self.ctx.space.dropped > 0 {
            self.diags.push(Diag {
                code: DiagCode::Unsupported,
                at: NONE,
                what: "executable memory beyond 2 GiB from the image base was ignored",
            });
        }
        self.find_noreturn_thunks();
        self.find_pointer_targets();
        self.seed(options);
        self.settle();
        if options.pointer_scan {
            self.stage = 2;
            self.pointer_stage();
        }
        if options.gap_scan {
            self.stage = 3;
            self.gap_stage();
        }
    }

    // ---- seeds -----------------------------------------------------------------------------

    /// Records the function at `entry`. Returns whether it is new (or was revived).
    fn add_function(&mut self, entry: u32, source: Source, strong: bool) -> bool {
        if let Some(&id) = self.by_entry.get(&entry) {
            let func = &mut self.funcs[id as usize];
            func.source = func.source.min(source);
            if strong && !func.strong {
                func.strong = true;
                self.ctx.strong.set(entry);
            }
            if func.alive {
                return false;
            }
            func.alive = true;
            func.explored = false;
            func.stage = self.stage;
            self.dirty.push(id);
        } else {
            let id = self.funcs.len() as u32;
            self.funcs.push(Func {
                entry,
                source,
                strong,
                stage: self.stage,
                alive: true,
                explored: false,
                overlap: false,
                data: FuncData::default(),
            });
            self.by_entry.insert(entry, id);
            if strong {
                self.ctx.strong.set(entry);
            }
            self.dirty.push(id);
        }
        self.ctx.entries.set(entry);
        self.entries_changed = true;
        true
    }

    fn seed(&mut self, options: &Options<'_>) {
        let image = self.ctx.image;
        let code = |d: &Self, va: u64| d.ctx.space.code_rva(va);
        for entry in image.entry_points() {
            if let Some(rva) = code(self, entry.va) {
                self.add_function(rva, Source::EntryPoint, true);
            }
        }
        for &va in options.extra_entries {
            if let Some(rva) = code(self, va) {
                self.add_function(rva, Source::User, true);
            }
        }
        for export in image.exports() {
            if let Some(rva) = export.va.and_then(|va| code(self, va)) {
                self.add_function(rva, Source::Export, true);
            }
        }
        let stubs: Vec<u32> = self.ctx.imports.stubs.iter().map(|s| s.0).collect();
        for rva in stubs {
            self.add_function(rva, Source::ImportStub, true);
        }
        if !options.use_hints {
            return;
        }
        for symbol in image.symbols().filter(|s| s.kind == SymbolKind::Function) {
            let Some(rva) = code(self, symbol.va) else { continue };
            self.add_function(rva, Source::Symbol, !is_cold_name(symbol.name));
            if options.noreturn_symbol.is_some_and(|known| known(symbol.name)) {
                self.ctx.noreturn.insert(rva);
            }
        }
        for hint in image.function_hints() {
            let strong = match hint.source {
                // A `.pdata` entry that continues another one is a fragment, like an FDE: it is a
                // function only if the jump structure does not say otherwise.
                HintSource::Pdata => !hint.flags.contains(HintFlags::CHAINED),
                HintSource::EhFrame if hint.flags.contains(HintFlags::STUBS) => continue,
                HintSource::EhFrame => false,
                HintSource::FunctionStarts | HintSource::CfGuard | HintSource::IfuncResolver => true,
                HintSource::Symbol => continue,
            };
            if let Some(rva) = code(self, hint.start) {
                self.add_function(rva, Source::UnwindHint, strong);
            }
        }
    }

    /// Addresses that hold `jmp [import slot]` for an import that never returns: a call of
    /// such an address ends its block even before the thunk itself is explored.
    fn find_noreturn_thunks(&mut self) {
        let imports = &self.ctx.imports;
        let stubs = imports.stubs.iter().filter(|s| imports.is_noreturn(s.1)).map(|s| s.0);
        self.ctx.noreturn.extend(stubs);
        let ctx = &self.ctx;
        if ctx.imports.is_empty() || !ctx.imports.noreturn.iter().any(|&n| n) {
            return;
        }
        const CHUNK: usize = 1 << 20;
        let found: Vec<u32> = ctx
            .space
            .ranges
            .par_iter()
            .flat_map(|range| {
                (0..range.bytes.len().div_ceil(CHUNK))
                    .into_par_iter()
                    .map(move |chunk| (range, chunk * CHUNK))
            })
            .flat_map_iter(|(range, from)| {
                let mut hits = Vec::new();
                I::scan_slot_jumps(
                    range.bytes,
                    ctx.space.va(range.rva),
                    from,
                    from + CHUNK,
                    &mut |at, slot| {
                        if ctx.imports.by_slot(slot).is_some_and(|import| ctx.imports.is_noreturn(import)) {
                            hits.push(range.rva + at as u32);
                        }
                    },
                );
                hits
            })
            .collect();
        self.ctx.noreturn.extend(found);
    }

    /// Collects the executable addresses stored in data: the targets of relocated pointers, or,
    /// in an image without relocations, every aligned 8-byte word of non-executable file-backed
    /// memory whose value is an executable address.
    fn find_pointer_targets(&mut self) {
        let ctx = &self.ctx;
        let image = ctx.image;
        let mut targets: Vec<u32> = if ctx.absolute {
            image
                .mappings()
                .par_iter()
                .filter(|m| !m.perm.executable() && m.file_size >= 8)
                .flat_map_iter(|m| {
                    let bytes = image.bytes_from(m.va).unwrap_or(&[]);
                    let skew = (m.va.wrapping_neg() & 7) as usize;
                    bytes.get(skew..).unwrap_or(&[]).chunks_exact(8).filter_map(|word| {
                        let value = u64::from_le_bytes(word.try_into().ok()?);
                        ctx.space.code_rva(value)
                    })
                })
                .collect()
        } else {
            image.pointer_slots().par_iter().filter_map(|slot| ctx.space.code_rva(slot.target)).collect()
        };
        targets.par_sort_unstable();
        targets.dedup();
        self.pointer_targets = targets;
    }

    fn address_taken(&self, rva: u32) -> bool {
        self.pointer_targets.binary_search(&rva).is_ok() || self.code_refs.contains(&rva)
    }

    // ---- exploration and consistency ---------------------------------------------------------

    /// Explores the dirty functions in parallel and records what they call.
    fn explore_dirty(&mut self) {
        let mut ids = std::mem::take(&mut self.dirty);
        let funcs = &self.funcs;
        ids.retain(|&id| funcs[id as usize].alive);
        ids.sort_unstable_by_key(|&id| funcs[id as usize].entry);
        ids.dedup();
        let ctx = &self.ctx;
        let results: Vec<FuncData> = ids
            .par_iter()
            .map_init(
                || Explorer::<I>::new(ctx),
                |explorer, &id| {
                    let func = &funcs[id as usize];
                    explorer.explore(func.entry, func.stage > 1)
                },
            )
            .collect();
        let mut called = Vec::new();
        for (&id, data) in ids.iter().zip(results) {
            self.work.explorations += 1;
            self.work.instructions_decoded += u64::from(data.insns);
            called
                .extend(data.calls.iter().filter_map(|c| c.direct()).filter(|&t| self.ctx.space.is_code(t)));
            self.code_refs.extend(data.refs.iter().copied());
            let func = &mut self.funcs[id as usize];
            func.data = data;
            func.explored = true;
            self.unchecked.push(id);
        }
        called.sort_unstable();
        called.dedup();
        for target in called {
            if self.ctx.entries.get(target) {
                // A direct call makes a weakly evidenced fragment a function.
                self.add_function(target, Source::CallTarget, true);
            } else if self.stage > 1 && self.ctx.frozen.get(target) {
                self.work.interior_calls += 1;
            } else if !self.junk.get(target) || self.stage == 1 {
                self.add_function(target, Source::CallTarget, true);
            }
        }
        self.weak_dirty = true;
        self.shared_dirty = true;
    }

    /// Brings the function set to a state where no pass has anything left to do.
    fn settle(&mut self) {
        let mut iterations = 0;
        loop {
            if !self.dirty.is_empty() {
                self.explore_dirty();
                continue;
            }
            iterations += 1;
            if iterations > MAX_SETTLE_ITERATIONS {
                self.diags.push(Diag {
                    code: DiagCode::SizeCutoff,
                    at: NONE,
                    what: "function boundaries did not settle: consistency passes stopped",
                });
                break;
            }
            if self.requeue_stale() || self.merge_weak() || self.split_shared() || self.infer_noreturn() {
                continue;
            }
            break;
        }
    }

    fn live(&self) -> impl ParallelIterator<Item = (u32, &Func)> {
        self.funcs.par_iter().enumerate().filter(|(_, f)| f.alive && f.explored).map(|(i, f)| (i as u32, f))
    }

    /// A function explored before one of the entries inside it was known is explored again: it
    /// now stops there.
    fn requeue_stale(&mut self) -> bool {
        if !std::mem::take(&mut self.entries_changed) {
            return false;
        }
        let entries = &self.ctx.entries;
        let stale: Vec<u32> = self
            .live()
            .filter(|(_, f)| {
                f.data.blocks.iter().any(|b| {
                    let from = if b.start == f.entry { b.start + 1 } else { b.start };
                    entries.any(from, b.end())
                })
            })
            .map(|(id, _)| id)
            .collect();
        self.dirty.extend(&stale);
        !stale.is_empty()
    }

    /// Boundary rule for weak entries: a fragment that is never called, whose address is not
    /// taken, and that exactly one other function jumps to belongs to that function.
    fn merge_weak(&mut self) -> bool {
        if !std::mem::take(&mut self.weak_dirty) || !self.funcs.iter().any(|f| f.alive && !f.strong) {
            return false;
        }
        #[derive(Clone, Copy)]
        struct Incoming {
            jumper: u32,
            /// Some reference is a jump or fall-in.
            direct: bool,
            /// Some reference is an entry of a jump table that is blocked by this fragment. The
            /// table's slots then explain why the fragment's address is stored in data.
            table: bool,
        }
        let ctx = &self.ctx;
        let weak = |rva: u32| ctx.entries.get(rva) && !ctx.strong.get(rva);
        let mut incoming: AddrMap<Incoming> = AddrMap::default();
        for (id, func) in self.funcs.iter().enumerate().filter(|(_, f)| f.alive && f.explored) {
            let mut note = |target: u32, direct: bool| {
                if target == func.entry || !weak(target) {
                    return;
                }
                let fresh = Incoming { jumper: id as u32, direct: false, table: false };
                let entry = incoming.entry(target).or_insert(fresh);
                entry.direct |= direct;
                entry.table |= !direct;
                if entry.jumper != id as u32 {
                    entry.jumper = MANY;
                }
            };
            func.data.blocks.iter().filter_map(|b| b.exit_target()).for_each(|t| note(t, true));
            func.data.blocked.iter().for_each(|&t| note(t, false));
        }
        let merges = |id: usize, fragment: &Func| -> Option<u32> {
            if !fragment.alive || fragment.strong {
                return None;
            }
            let reference = incoming.get(&fragment.entry)?;
            let jumper = self.funcs.get(reference.jumper as usize)?;
            let ok = reference.jumper != id as u32
                && jumper.stage <= fragment.stage
                && (reference.table || !self.address_taken(fragment.entry));
            ok.then_some(reference.jumper)
        };
        let mut demote: Vec<(u32, u32)> = self
            .funcs
            .iter()
            .enumerate()
            .filter_map(|(id, fragment)| Some((id as u32, merges(id, fragment)?)))
            .collect();
        // A jump table resolves only if every fragment it targets can be merged.
        let merged: AddrSet = demote.iter().map(|&(id, _)| self.funcs[id as usize].entry).collect();
        demote.retain(|&(id, jumper)| {
            let entry = self.funcs[id as usize].entry;
            let by_table_only = incoming.get(&entry).is_some_and(|r| !r.direct);
            !by_table_only || self.funcs[jumper as usize].data.blocked.iter().all(|t| merged.contains(t))
        });
        for &(id, jumper) in &demote {
            let fragment = &mut self.funcs[id as usize];
            fragment.alive = false;
            self.ctx.entries.clear(fragment.entry);
            self.dirty.push(jumper);
            self.work.merged_fragments += 1;
        }
        !demote.is_empty()
    }

    /// Marks every byte of every block; `twice` gets the bytes two functions cover.
    fn claims(&self) -> (Bits, Bits) {
        let (claimed, twice) = (AtomicBits::new(&self.ctx.space), AtomicBits::new(&self.ctx.space));
        self.live().for_each(|(_, f)| {
            for block in &f.data.blocks {
                claimed.claim(block.start, block.end(), &twice);
            }
        });
        (claimed.into_bits(), twice.into_bits())
    }

    /// Ownership rule: code that two functions reach becomes a function of its own, entered at
    /// the first shared address of each shared stretch.
    fn split_shared(&mut self) -> bool {
        if !std::mem::take(&mut self.shared_dirty) {
            return false;
        }
        let (_, twice) = self.claims();
        if twice.count() == 0 {
            return false;
        }
        let ctx = &self.ctx;
        struct Shared {
            id: u32,
            heads: Vec<u32>,
            /// A shared stretch starts inside one of this function's instructions.
            misaligned: bool,
        }
        let shared: Vec<Shared> = self
            .live()
            .filter(|(_, f)| !f.overlap)
            .filter_map(|(id, f)| {
                let mut out = Shared { id, heads: Vec::new(), misaligned: false };
                for block in &f.data.blocks {
                    let mut from = block.start;
                    while let Some(start) = twice.next_set(from, block.end()) {
                        if start != f.entry {
                            if start == block.start || is_boundary::<I>(ctx, block.start, start) {
                                out.heads.push(start);
                            } else {
                                out.misaligned = true;
                            }
                        }
                        from = twice.next_clear(start, block.end()).unwrap_or(block.end());
                    }
                }
                (!out.heads.is_empty() || out.misaligned).then_some(out)
            })
            .collect();
        // Functions whose instructions overlap at different boundaries cannot be reconciled:
        // they are flagged and left alone, and so is whoever shares bytes with them.
        let mut vetoed = Bits::new(&ctx.space);
        for s in shared.iter().filter(|s| s.misaligned) {
            for block in &self.funcs[s.id as usize].data.blocks {
                vetoed.set_range(block.start, block.end());
            }
        }
        let mut heads = Vec::new();
        let mut redo = Vec::new();
        for s in &shared {
            let conflict = s.misaligned || s.heads.iter().any(|&h| vetoed.get(h));
            if conflict {
                let func = &mut self.funcs[s.id as usize];
                func.overlap = true;
                self.diags.push(Diag {
                    code: DiagCode::FunctionBoundary,
                    at: func.entry,
                    what: "instructions overlap those of another function at different boundaries",
                });
            } else {
                heads.extend(&s.heads);
                redo.push(s.id);
            }
        }
        heads.sort_unstable();
        heads.dedup();
        if heads.is_empty() {
            return false;
        }
        for head in heads {
            self.add_function(head, Source::SharedTail, false);
        }
        self.dirty.extend(redo);
        true
    }

    // ---- noreturn ----------------------------------------------------------------------------

    /// Proves functions noreturn to a fixpoint and queues the callers whose graphs still
    /// continue after a call to one of them.
    fn infer_noreturn(&mut self) -> bool {
        let mut candidates = std::mem::take(&mut self.unchecked);
        candidates.sort_unstable();
        candidates.dedup();
        let mut proven: Vec<u32> = Vec::new();
        loop {
            let ctx = &self.ctx;
            let funcs = &self.funcs;
            let (handlers, unreliable) = (&self.handler_ranges, self.unwind_unreliable);
            let round: Vec<u32> = candidates
                .par_iter()
                .map(|&id| &funcs[id as usize])
                .filter(|f| f.alive && f.explored && !ctx.noreturn.contains(&f.entry))
                .filter(|f| !may_return(f, ctx) && !unwinder_may_enter(f, handlers, unreliable))
                .map(|f| f.entry)
                .collect();
            if round.is_empty() {
                break;
            }
            self.ctx.noreturn.extend(round.iter().copied());
            let fresh: AddrSet = round.iter().copied().collect();
            proven.extend(round);
            // Only functions that reach a newly proven one can change.
            let ctx = &self.ctx;
            candidates = self
                .live()
                .filter(|(_, f)| !ctx.noreturn.contains(&f.entry))
                .filter(|(_, f)| {
                    f.data.calls.iter().filter_map(|c| c.direct()).any(|t| fresh.contains(&t))
                        || f.data.blocks.iter().filter_map(|b| b.exit_target()).any(|t| fresh.contains(&t))
                })
                .map(|(id, _)| id)
                .collect();
        }
        if proven.is_empty() {
            return false;
        }
        let proven: AddrSet = proven.into_iter().collect();
        let affected: Vec<u32> = self
            .live()
            .filter(|(_, f)| {
                (0..f.data.blocks.len()).any(|index| {
                    let calls = f.data.calls_of(index);
                    let ends = f.data.blocks[index].kind() == Kind::NoReturnCall;
                    let checked = if ends { &calls[..calls.len().saturating_sub(1)] } else { calls };
                    checked.iter().filter_map(|c| c.direct()).any(|t| proven.contains(&t))
                })
            })
            .map(|(id, _)| id)
            .collect();
        self.dirty.extend(&affected);
        !affected.is_empty()
    }

    // ---- lower-confidence stages --------------------------------------------------------------

    /// Freezes the bytes of every current function and turns recovered jump tables that lie in
    /// executable memory into data ranges.
    fn freeze(&mut self) {
        let (claimed, _) = self.claims();
        self.ctx.frozen = claimed;
        let ctx = &self.ctx;
        let mut data = ctx.data.clone();
        for func in self.funcs.iter().filter(|f| f.alive) {
            for table in &func.data.tables {
                let bytes = u64::from(table.targets_len) * u64::from(table.entry.size);
                let start = ctx.space.rva(table.table_va);
                let end = table.table_va.checked_add(bytes).and_then(|end| ctx.space.rva(end));
                if let (Some(start), Some(end)) = (start, end)
                    && ctx.space.is_code(start)
                {
                    data.push((start, end));
                }
            }
        }
        normalize_ranges(&mut data);
        self.ctx.data = data;
    }

    /// In an image without relocations any data word may look like a code address; ask for a
    /// sign that a function starts there.
    fn plausible_start(&self, rva: u32) -> bool {
        let ctx = &self.ctx;
        if !ctx.absolute || rva % 16 == 0 {
            return true;
        }
        let Some(before) = rva.checked_sub(1).filter(|&b| ctx.space.is_code(b)) else { return true };
        let byte = ctx.space.bytes_from(before).and_then(|b| b.first().copied());
        ctx.frozen.get(before) || matches!(byte, Some(0xCC | 0x90 | 0xC3 | 0x00))
    }

    /// Validates `candidates` (sorted) by exploring each against the frozen state; returns the
    /// ones that decode cleanly.
    fn validate(&mut self, candidates: &[u32]) -> Vec<u32> {
        let ctx = &self.ctx;
        let verdicts: Vec<(bool, u32)> = candidates
            .par_iter()
            .map_init(
                || Explorer::<I>::new(ctx),
                |explorer, &rva| {
                    let data = explorer.explore(rva, true);
                    (is_clean(&data), data.insns)
                },
            )
            .collect();
        let mut accepted = Vec::new();
        for (&rva, (clean, insns)) in candidates.iter().zip(verdicts) {
            self.work.explorations += 1;
            self.work.instructions_decoded += u64::from(insns);
            if clean {
                accepted.push(rva);
            } else {
                self.junk.set(rva);
                self.work.rejected_candidates += 1;
            }
        }
        accepted
    }

    /// Stage 2: addresses stored in data or materialised by code become functions when they
    /// are unclaimed and decode cleanly.
    fn pointer_stage(&mut self) {
        for _ in 0..MAX_CANDIDATE_ROUNDS {
            self.freeze();
            let ctx = &self.ctx;
            let open = |rva: &u32| {
                ctx.space.is_code(*rva)
                    && !ctx.frozen.get(*rva)
                    && !ctx.entries.get(*rva)
                    && !self.junk.get(*rva)
            };
            let mut candidates: Vec<u32> =
                self.pointer_targets.iter().chain(self.code_refs.iter()).copied().filter(open).collect();
            candidates.sort_unstable();
            candidates.dedup();
            candidates.retain(|&rva| {
                ctx.data_boundary(rva, rva + 1).is_none()
                    && self.plausible_start(rva)
                    && ctx.space.bytes_from(rva).is_some_and(|bytes| I::padding_len(bytes) == 0)
            });
            let accepted = self.validate(&candidates);
            if accepted.is_empty() {
                break;
            }
            for rva in accepted {
                let source = if self.pointer_targets.binary_search(&rva).is_ok() {
                    Source::Pointer
                } else {
                    Source::CodeRef
                };
                self.add_function(rva, source, false);
            }
            self.settle();
        }
    }

    /// The maximal runs of executable bytes no function owns.
    fn gaps(&self) -> Vec<(u32, u32)> {
        let frozen = &self.ctx.frozen;
        let mut gaps = Vec::new();
        for range in &self.ctx.space.ranges {
            let mut from = range.rva;
            while let Some(start) = frozen.next_clear(from, range.end()) {
                let end = frozen.next_set(start, range.end()).unwrap_or(range.end());
                gaps.push((start, end));
                from = end;
            }
        }
        gaps
    }

    /// Stage 3: unclaimed executable bytes that are not padding and decode cleanly.
    fn gap_stage(&mut self) {
        for _ in 0..MAX_CANDIDATE_ROUNDS {
            self.freeze();
            let gaps = self.gaps();
            let ctx = &self.ctx;
            let junk = &self.junk;
            let found: Vec<GapScan> = gaps
                .par_iter()
                .map_init(|| Explorer::<I>::new(ctx), |explorer, &gap| scan_gap(explorer, ctx, junk, gap))
                .collect();
            let mut accepted = Vec::new();
            for scan in found {
                self.work.explorations += scan.explorations;
                self.work.instructions_decoded += scan.decoded;
                self.work.rejected_candidates += scan.rejected.len() as u64;
                for (start, end) in scan.rejected {
                    self.junk.set_range(start, end);
                }
                accepted.extend(scan.accepted);
            }
            if accepted.is_empty() {
                break;
            }
            for rva in accepted {
                self.add_function(rva, Source::GapScan, false);
            }
            self.settle();
        }
    }

    /// Coverage of the executable bytes by the final function set:
    /// `(in functions, padding, data, unexplained)`.
    pub fn coverage(&mut self) -> (u64, u64, u64, u64) {
        self.freeze();
        let ctx = &self.ctx;
        let in_functions = ctx.frozen.count();
        let gaps = self.gaps();
        let (padding, data, other) = gaps
            .par_iter()
            .map(|&(start, end)| {
                let (mut padding, mut data, mut other) = (0u64, 0u64, 0u64);
                let mut at = start;
                while at < end {
                    if let Some(index) = ctx.data.get(ctx.data.partition_point(|r| r.1 <= at))
                        && index.0 <= at
                    {
                        let stop = index.1.min(end);
                        data += u64::from(stop - at);
                        at = stop;
                        continue;
                    }
                    let bytes = ctx.space.bytes_from(at).unwrap_or(&[]);
                    let bytes = bytes.get(..(end - at) as usize).unwrap_or(bytes);
                    match I::padding_len(bytes) {
                        0 => {
                            other += 1;
                            at += 1;
                        }
                        n => {
                            padding += n as u64;
                            at += n as u32;
                        }
                    }
                }
                (padding, data, other)
            })
            .reduce(|| (0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
        (in_functions, padding, data, other)
    }
}

/// Whether the exception unwinder may enter `func` at a landing pad: some of its code lies in a
/// range whose unwind record names a handler, or the unwind tables could not be read and the
/// function makes calls. Paths from the entry then say nothing about whether it returns.
fn unwinder_may_enter(func: &Func, handlers: &[(u32, u32)], unreliable: bool) -> bool {
    if unreliable && !func.data.calls.is_empty() {
        return true;
    }
    func.data.blocks.iter().any(|b| {
        let index = handlers.partition_point(|r| r.1 <= b.start);
        handlers.get(index).is_some_and(|r| r.0 < b.end())
    })
}

/// Whether a candidate function decoded without anything that speaks against it being code.
fn is_clean(data: &FuncData) -> bool {
    let bad = flag::INVALID | flag::UNKNOWN | flag::SUSPICIOUS | flag::TABLES_OFF;
    !data.blocks.is_empty() && data.flags & bad == 0
}

/// Whether decoding from `start` reaches `target` exactly.
fn is_boundary<I: Isa>(ctx: &Ctx<'_>, start: u32, target: u32) -> bool {
    let Some(bytes) = ctx.space.bytes_from(start) else { return false };
    let mut cursor = I::cursor(bytes, ctx.space.va(start));
    let mut at = start;
    while at < target {
        match cursor.step() {
            step if step.flow == Flow::Invalid => return false,
            step => at += step.len,
        }
    }
    at == target
}

/// Whether some path from the entry of `func` may return to its caller, taking calls of
/// functions already known not to return (and of the function itself) as ends of their paths.
fn may_return(func: &Func, ctx: &Ctx<'_>) -> bool {
    let data = &func.data;
    let never = |target: u32| target == func.entry || ctx.noreturn.contains(&target);
    let Some(entry) = data.block_at(func.entry) else { return true };
    let mut seen = vec![false; data.blocks.len()];
    let mut work = vec![entry];
    seen[entry] = true;
    while let Some(index) = work.pop() {
        let block = &data.blocks[index];
        let cut = block.kind() == Kind::NoReturnCall
            || data.calls_of(index).iter().any(|c| match (c.direct(), c.import()) {
                (Some(target), _) => never(target),
                (_, Some(import)) => ctx.imports.is_noreturn(import),
                _ => false,
            });
        if cut {
            continue;
        }
        let mut follow = |target: u32| {
            if let Some(next) = data.block_at(target)
                && !std::mem::replace(&mut seen[next], true)
            {
                work.push(next);
            }
        };
        match block.kind() {
            Kind::Return | Kind::IndirectJump | Kind::Invalid | Kind::Unknown | Kind::TrapBreak => {
                return true;
            }
            Kind::TrapUndefined | Kind::NoReturnCall => {}
            Kind::TailCall | Kind::FallInto => {
                let ends = match block.payload {
                    NONE => false,
                    tagged if tagged & IMPORT_TAG != 0 => ctx.imports.is_noreturn(tagged & !IMPORT_TAG),
                    target => never(target),
                };
                if !ends {
                    return true;
                }
            }
            Kind::CondTail => {
                if !never(block.payload) {
                    return true;
                }
                follow(block.end());
            }
            Kind::Fallthrough => follow(block.end()),
            Kind::Jump => follow(block.payload),
            Kind::CondJump => {
                follow(block.payload);
                follow(block.end());
            }
            Kind::Switch => data.table_targets_of(block.payload).iter().for_each(|&t| follow(t)),
        }
    }
    false
}

struct GapScan {
    accepted: Vec<u32>,
    rejected: Vec<(u32, u32)>,
    explorations: u64,
    decoded: u64,
}

/// Walks one gap from its start: padding is skipped; the first other byte is a function
/// candidate; after an accepted candidate the walk continues behind its code.
fn scan_gap<I: Isa>(
    explorer: &mut Explorer<'_, '_, I>,
    ctx: &Ctx<'_>,
    junk: &Bits,
    gap: (u32, u32),
) -> GapScan {
    let mut out = GapScan { accepted: Vec::new(), rejected: Vec::new(), explorations: 0, decoded: 0 };
    // Blocks of the functions accepted in this gap: start -> end.
    let mut local: BTreeMap<u32, u32> = BTreeMap::new();
    explorer.overlay_reset();
    let mut at = gap.0;
    while at < gap.1 {
        if let Some((_, &end)) = local.range(..=at).next_back().filter(|(_, end)| **end > at) {
            at = end;
            continue;
        }
        if let Some(range) = ctx.data.get(ctx.data.partition_point(|r| r.1 <= at)).filter(|r| r.0 <= at) {
            at = range.1;
            continue;
        }
        if junk.get(at) {
            at += 1;
            continue;
        }
        let Some(bytes) = ctx.space.bytes_from(at) else { break };
        let bytes = bytes.get(..(gap.1 - at) as usize).unwrap_or(bytes);
        let padding = I::padding_len(bytes);
        if padding > 0 {
            at += padding as u32;
            continue;
        }
        let data = explorer.explore(at, true);
        out.explorations += 1;
        out.decoded += u64::from(data.insns);
        if is_clean(&data) {
            out.accepted.push(at);
            for block in &data.blocks {
                local.insert(block.start, block.end());
            }
            explorer.overlay_claim(&data);
        } else {
            // Resynchronise at the next instruction when the first one decodes.
            let len = match I::cursor(bytes, ctx.space.va(at)).step() {
                step if step.flow == Flow::Invalid => 1,
                step => step.len,
            };
            out.rejected.push((at, at + len));
            at += len;
        }
    }
    out
}

/// `foo.cold`, `foo.cold.3`: gcc's name for the unlikely part it split off `foo`.
pub(crate) fn is_cold_name(name: &str) -> bool {
    let Some(at) = name.rfind(".cold") else { return false };
    match name[at + 5..].strip_prefix('.') {
        Some(digits) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
        None => name.len() == at + 5,
    }
}

#[cfg(test)]
mod tests {
    use super::is_cold_name;

    #[test]
    fn cold_names() {
        assert!(is_cold_name("sqlite3VdbeExec.cold"));
        assert!(is_cold_name("foo.cold.12"));
        assert!(is_cold_name("foo.isra.0.cold"));
        assert!(!is_cold_name("foo.cold.x"));
        assert!(!is_cold_name("foo.coldness"));
        assert!(!is_cold_name("cold"));
        assert!(!is_cold_name("foo.part.0"));
    }
}
