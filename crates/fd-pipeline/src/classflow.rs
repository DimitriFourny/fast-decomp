//! The whole-program class flow (CLASSES.md part 2, "The class flow"): which C++ class the
//! objects in parameters, results and fields hold, from what the functions store, pass and
//! return, solved once after the bottom-up pass on compact per-function records, and given back
//! to the functions whose text changes (the second pass, `TypeContext::flow`).
//!
//! The merge of two classes is their nearest common ancestor through primary bases (`join`):
//! a field holding a `Control` here and a `Node2D` there holds a `CanvasItem`; unrelated classes
//! give no class (the lattice's top, absorbing). Everything is presentation (`likely`).

use std::time::Instant;

use fd_analysis::types::{FlowKind, Types};
use fd_classes::{ClassId, ClassIndex};
use fd_discover::{FuncId, Program};
use fd_ir::Inst;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::classtypes::ClassTypes;

/// The lattice: no evidence, conflicting evidence (unrelated classes), or a class (`c + 2`).
const BOTTOM: u32 = 0;
const TOP: u32 = 1;

fn class_of(v: u32) -> Option<ClassId> {
    (v >= 2).then(|| ClassId(v - 2))
}

fn value(c: ClassId) -> u32 {
    c.0.saturating_add(2)
}

/// Evaluations of one function's record beyond which it is no longer re-evaluated (the solve
/// is monotone except where a base's class moves past a field's owner; this bounds it).
const MAX_EVALUATIONS: u32 = 64;

/// Rounds of the local fixpoint inside one record (chains of loads `a->b->c`).
const LOCAL_ROUNDS: usize = 8;

/// No class (in `LocalRec::class`).
const NONE: u32 = u32::MAX;

/// One local of a record: its value (the first pass's instruction), the class the function's
/// own evidence gives it, flags, and how far its accesses reach.
#[derive(Clone, Copy, Debug)]
struct LocalRec {
    value: u32,
    class: u32,
    flags: u8,
    extent: u32,
    slots: u32,
    vcalls: u32,
}

const THIS: u8 = 1;
const PRINTED: u8 = 2;

/// One fact of a record: the local (`NONE` for a forwarded result), what kind, and its
/// operands (slot; callee, class or base local; offset).
#[derive(Clone, Copy, Debug)]
struct FactRec {
    local: u32,
    kind: u8,
    slot: u8,
    a: u32,
    b: u32,
}

const K_PARAM: u8 = 0;
const K_RESULT: u8 = 1;
const K_LOAD: u8 = 2;
const K_BUILT: u8 = 3;
const K_ARG: u8 = 4;
const K_STORE: u8 = 5;
const K_RETURN: u8 = 6;
const K_FORWARD: u8 = 7;

/// What one function contributes, kept from its first pass until the solve.
#[derive(Clone, Debug, Default)]
pub(crate) struct FlowRecord {
    locals: Box<[LocalRec]>,
    /// Sorted by local.
    facts: Box<[FactRec]>,
}

impl FlowRecord {
    /// The record of a function's type facts; `None` when it has none.
    pub(crate) fn of(program: &Program, types: &Types) -> Option<FlowRecord> {
        if types.flow.is_empty() {
            return None;
        }
        let local = |v: Inst| {
            types.flow_locals.binary_search_by_key(&v, |l| l.value).map_or(NONE, |i| i as u32)
        };
        let func = |va: fd_core::Va| program.function_at(va).map(FuncId::as_u32);
        let mut facts = Vec::with_capacity(types.flow.len());
        for f in &types.flow {
            let (kind, slot, a, b) = match f.kind {
                FlowKind::Param(k) => (K_PARAM, k, 0, 0),
                FlowKind::Result(t) => match func(t) {
                    Some(g) => (K_RESULT, 0, g, 0),
                    None => continue,
                },
                FlowKind::Load { base, offset } => (K_LOAD, 0, local(base), offset),
                FlowKind::Built(c) => (K_BUILT, 0, c, 0),
                FlowKind::Arg { callee, slot } => match func(callee) {
                    Some(g) => (K_ARG, slot, g, 0),
                    None => continue,
                },
                FlowKind::Store { base, offset } => (K_STORE, 0, local(base), offset),
                FlowKind::Return => (K_RETURN, 0, 0, 0),
                FlowKind::Forward(t) => match func(t) {
                    Some(g) => (K_FORWARD, 0, g, 0),
                    None => continue,
                },
            };
            let local = if kind == K_FORWARD { NONE } else { local(f.value) };
            if (kind != K_FORWARD && local == NONE) || (matches!(kind, K_LOAD | K_STORE) && a == NONE) {
                continue;
            }
            facts.push(FactRec { local, kind, slot, a, b });
        }
        facts.sort_by_key(|f| f.local);
        let locals = types
            .flow_locals
            .iter()
            .map(|l| LocalRec {
                value: l.value.as_u32(),
                class: l.class.unwrap_or(NONE),
                flags: if l.this { THIS } else { 0 } | if l.printed { PRINTED } else { 0 },
                extent: l.extent,
                slots: l.slots,
                vcalls: l.vcalls,
            })
            .collect();
        Some(FlowRecord { locals, facts: facts.into() })
    }

    fn bytes(&self) -> usize {
        self.locals.len() * size_of::<LocalRec>() + self.facts.len() * size_of::<FactRec>()
    }
}

/// What the solve found, for the statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlowStats {
    /// Functions with a record, their locals and facts, and the records' bytes.
    pub records: u64,
    pub locals: u64,
    pub facts: u64,
    pub bytes: u64,
    /// Record evaluations of the solve, and functions that reached the evaluation bound.
    pub evaluations: u64,
    pub capped: u64,
    /// Parameters (function and slot), results and fields (class and offset) with a class, and
    /// those whose evidence conflicts (unrelated classes).
    pub params: u64,
    pub params_conflict: u64,
    pub results: u64,
    pub results_conflict: u64,
    pub fields: u64,
    pub fields_conflict: u64,
    /// Printed values the flow gives a class their own evidence did not (or a more derived
    /// one), the virtual calls through them, and the functions processed again for them.
    pub typed: u64,
    pub refined: u64,
    pub receivers: u64,
    pub functions: u64,
    /// A value typed by the flow whose accesses or slots lie beyond its class (a downcast in
    /// the code): narrowed to the one class of the subtree they fit, or left without a class.
    pub narrowed: u64,
    pub downcasts: u64,
    /// Loads from a field beyond the base's known size (no field of that class).
    pub beyond: u64,
    pub seconds: f64,
}

/// The solution: per function, the values of its first pass to give a class in the second.
pub(crate) struct FlowSolution {
    /// (function, value, class), sorted.
    pub assignments: Vec<(u32, u32, u32)>,
    /// Per field (class, offset): its class (the pointee of `types.h`'s pointer fields).
    pub fields: Vec<((u32, u32), ClassId)>,
    pub stats: FlowStats,
}

impl FlowSolution {
    /// The values of function `f` to type, (value, class), sorted by value.
    pub(crate) fn of(&self, f: FuncId) -> impl Iterator<Item = (Inst, u32)> + '_ {
        let f = f.as_u32();
        let start = self.assignments.partition_point(|a| a.0 < f);
        self.assignments[start..].iter().take_while(move |a| a.0 == f).map(|a| (Inst::from_u32(a.1), a.2))
    }
}

/// The class hierarchy as the solve asks it.
struct Hierarchy<'a> {
    index: &'a ClassIndex,
    types: &'a ClassTypes,
}

impl Hierarchy<'_> {
    /// The nearest common ancestor through primary bases, or `TOP`.
    fn join(&self, a: u32, b: u32) -> u32 {
        if a == b || b == BOTTOM {
            return a;
        }
        if a == BOTTOM {
            return b;
        }
        let (Some(x), Some(y)) = (class_of(a), class_of(b)) else { return TOP };
        let mut at = Some(x);
        for _ in 0..64 {
            match at {
                Some(c) if self.types.is_primary_ancestor(c, y) => return value(c),
                Some(c) => at = self.types.primary_base(c),
                None => break,
            }
        }
        TOP
    }

    /// `d` is `b` or derives from it through primary bases.
    fn derives(&self, d: ClassId, b: ClassId) -> bool {
        self.types.is_primary_ancestor(b, d)
    }

    fn size(&self, c: ClassId) -> Option<u32> {
        self.index.get(c)?.size
    }

    /// The class whose layout holds the 8 bytes at `offset` of an object of class `c`: the
    /// most-base class of the primary chain whose known size contains them (layouts attribute
    /// fields to bases the same way), else `c`; `None` when `c`'s own known size does not.
    fn owner(&self, c: ClassId, offset: u32) -> Option<ClassId> {
        let end = u64::from(offset) + 8;
        if self.size(c).is_some_and(|s| end > u64::from(s)) {
            return None;
        }
        let mut owner = c;
        let mut at = self.types.primary_base(c);
        for _ in 0..64 {
            let Some(b) = at else { break };
            if self.size(b).is_some_and(|s| end <= u64::from(s)) {
                owner = b;
            }
            at = self.types.primary_base(b);
        }
        Some(owner)
    }

    /// An object of class `c` can have the local's accesses and virtual calls: they lie inside
    /// its known size and its primary table.
    fn fits(&self, c: ClassId, l: &LocalRec) -> bool {
        self.size(c).is_none_or(|s| l.extent <= s) && l.slots <= self.types.slot_count(c)
    }
}

/// Solves the records (by function id; `None`: no record) with the class model. `complete[f]`:
/// every caller of `f` is known (its parameters' classes come from them).
pub(crate) fn solve(
    records: &[Option<&FlowRecord>],
    complete: &[bool],
    index: &ClassIndex,
    types: &ClassTypes,
) -> FlowSolution {
    let clock = Instant::now();
    let h = Hierarchy { index, types };
    let n = records.len();
    let mut stats = FlowStats::default();
    for r in records.iter().flatten() {
        stats.records += 1;
        stats.locals += r.locals.len() as u64;
        stats.facts += r.facts.len() as u64;
        stats.bytes += r.bytes() as u64;
    }
    let mut state = State {
        h: &h,
        records,
        complete,
        params: vec![BOTTOM; n * 6],
        results: vec![BOTTOM; n],
        fields: FxHashMap::default(),
        readers: FxHashMap::default(),
        subscribed: FxHashSet::default(),
        result_readers: result_readers(records),
        queue: std::collections::VecDeque::new(),
        queued: vec![false; n],
        evaluations: vec![0; n],
        classes: Vec::new(),
        counting: false,
        stats: &mut stats,
    };
    for (f, r) in records.iter().enumerate() {
        if r.is_some() {
            state.push(f as u32);
        }
    }
    while let Some(f) = state.queue.pop_front() {
        state.queued[f as usize] = false;
        if state.evaluations[f as usize] >= MAX_EVALUATIONS {
            continue;
        }
        state.evaluations[f as usize] += 1;
        state.evaluate(f, true);
    }
    state.stats.evaluations = state.evaluations.iter().map(|&e| u64::from(e)).sum();
    state.stats.capped = state.evaluations.iter().filter(|&&e| e >= MAX_EVALUATIONS).count() as u64;

    // The final classes of every record's printed values.
    state.counting = true;
    let mut assignments = Vec::new();
    for f in 0..n {
        let Some(r) = records[f] else { continue };
        state.evaluate(f as u32, false);
        let before = assignments.len();
        for (i, l) in r.locals.iter().enumerate() {
            let Some(c) = class_of(state.classes[i]) else { continue };
            if l.flags & PRINTED == 0 || l.flags & THIS != 0 {
                continue;
            }
            let first = (l.class != NONE).then_some(ClassId(l.class));
            let refines = first.is_some_and(|p| p != c && h.derives(c, p));
            if first.is_some() && !refines {
                continue;
            }
            let class = if h.fits(c, l) {
                c
            } else {
                // The code uses the object beyond its class: a more derived class, provable
                // only when one class of the subtree (and its descendants) fits.
                let fitting: Vec<ClassId> =
                    index.subtree(c).into_iter().filter(|&d| h.derives(d, c) && h.fits(d, l)).collect();
                let minimal: Vec<ClassId> = fitting
                    .iter()
                    .copied()
                    .filter(|&d| !fitting.iter().any(|&e| e != d && h.derives(d, e)))
                    .collect();
                match minimal[..] {
                    [one] if first.is_none_or(|p| h.derives(one, p)) => {
                        state.stats.narrowed += 1;
                        one
                    }
                    _ => {
                        state.stats.downcasts += 1;
                        continue;
                    }
                }
            };
            if refines {
                state.stats.refined += 1;
            } else {
                state.stats.typed += 1;
            }
            state.stats.receivers += u64::from(l.vcalls);
            assignments.push((f as u32, l.value, class.0));
        }
        if assignments.len() > before {
            state.stats.functions += 1;
        }
    }
    assignments.sort_unstable();
    for (k, &v) in state.params.iter().enumerate() {
        if complete.get(k / 6).copied().unwrap_or(false) {
            match v {
                TOP => state.stats.params_conflict += 1,
                v if v >= 2 => state.stats.params += 1,
                _ => {}
            }
        }
    }
    for &v in &state.results {
        match v {
            TOP => state.stats.results_conflict += 1,
            v if v >= 2 => state.stats.results += 1,
            _ => {}
        }
    }
    let mut fields: Vec<((u32, u32), ClassId)> = Vec::new();
    for (&key, &v) in &state.fields {
        match class_of(v) {
            Some(c) => fields.push((key, c)),
            None if v == TOP => state.stats.fields_conflict += 1,
            None => {}
        }
    }
    fields.sort_unstable();
    stats.fields = fields.len() as u64;
    stats.seconds = clock.elapsed().as_secs_f64();
    FlowSolution { assignments, fields, stats }
}

/// Per function, the records that read its result (a call's result, a forwarded one).
fn result_readers(records: &[Option<&FlowRecord>]) -> Vec<Vec<u32>> {
    let mut readers = vec![Vec::new(); records.len()];
    for (f, r) in records.iter().enumerate() {
        let Some(r) = r else { continue };
        for fact in r.facts.iter().filter(|x| matches!(x.kind, K_RESULT | K_FORWARD)) {
            if let Some(list) = readers.get_mut(fact.a as usize)
                && list.last() != Some(&(f as u32))
            {
                list.push(f as u32);
            }
        }
    }
    readers
}

struct State<'a, 's> {
    h: &'a Hierarchy<'a>,
    records: &'a [Option<&'a FlowRecord>],
    complete: &'a [bool],
    /// Per function and integer argument slot, per function, per field (class, offset): the
    /// class that flows there.
    params: Vec<u32>,
    results: Vec<u32>,
    fields: FxHashMap<(u32, u32), u32>,
    /// Per field, the functions that load it (subscribed as their loads resolve).
    readers: FxHashMap<(u32, u32), Vec<u32>>,
    subscribed: FxHashSet<(u32, u32, u32)>,
    result_readers: Vec<Vec<u32>>,
    queue: std::collections::VecDeque<u32>,
    queued: Vec<bool>,
    evaluations: Vec<u32>,
    /// The classes of the record being evaluated, per local.
    classes: Vec<u32>,
    /// The final evaluation: count what it finds.
    counting: bool,
    stats: &'s mut FlowStats,
}

impl State<'_, '_> {
    fn push(&mut self, f: u32) {
        if let Some(q) = self.queued.get_mut(f as usize)
            && !*q
            && self.records.get(f as usize).is_some_and(Option::is_some)
        {
            *q = true;
            self.queue.push_back(f);
        }
    }

    /// The field a load or store of `offset` through a base of class `base` names.
    fn field(&mut self, base: u32, offset: u32) -> Option<(u32, u32)> {
        let c = class_of(base)?;
        match self.h.owner(c, offset) {
            Some(owner) => Some((owner.0, offset)),
            None => {
                self.stats.beyond += u64::from(self.counting);
                None
            }
        }
    }

    /// Computes the classes of record `f`'s locals from the current solution, then (with
    /// `propagate`) joins them into what its facts flow to, queueing the readers of what changed.
    fn evaluate(&mut self, f: u32, propagate: bool) {
        let Some(r) = self.records[f as usize] else { return };
        let complete = self.complete.get(f as usize).copied().unwrap_or(false);
        self.classes.clear();
        self.classes.resize(r.locals.len(), BOTTOM);
        for _ in 0..LOCAL_ROUNDS {
            let mut changed = false;
            let mut at = 0;
            for (i, l) in r.locals.iter().enumerate() {
                let mut sources = BOTTOM;
                while at < r.facts.len() && r.facts[at].local < i as u32 {
                    at += 1;
                }
                let mut k = at;
                while k < r.facts.len() && r.facts[k].local == i as u32 {
                    let fact = r.facts[k];
                    k += 1;
                    let from = match fact.kind {
                        K_PARAM if complete => self.params[f as usize * 6 + usize::from(fact.slot.min(5))],
                        K_RESULT => self.results.get(fact.a as usize).copied().unwrap_or(BOTTOM),
                        K_BUILT => value(ClassId(fact.a)),
                        K_LOAD => {
                            let base = self.classes.get(fact.a as usize).copied().unwrap_or(BOTTOM);
                            match self.field(base, fact.b) {
                                Some(key) => {
                                    if propagate && self.subscribed.insert((key.0, key.1, f)) {
                                        self.readers.entry(key).or_default().push(f);
                                    }
                                    self.fields.get(&key).copied().unwrap_or(BOTTOM)
                                }
                                None => BOTTOM,
                            }
                        }
                        _ => BOTTOM,
                    };
                    sources = self.h.join(sources, from);
                }
                let class = if l.flags & THIS != 0 && l.class != NONE {
                    value(ClassId(l.class))
                } else if l.class != NONE {
                    // The function's own evidence is a lower bound: what flows in refines it
                    // when it is a class derived from it.
                    let bound = ClassId(l.class);
                    match class_of(sources) {
                        Some(s) if self.h.derives(s, bound) => sources,
                        _ => value(bound),
                    }
                } else {
                    sources
                };
                if self.classes[i] != class {
                    self.classes[i] = class;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if !propagate {
            return;
        }
        for k in 0..r.facts.len() {
            let fact = r.facts[k];
            let class = match fact.kind {
                K_FORWARD => self.results.get(fact.a as usize).copied().unwrap_or(BOTTOM),
                _ => self.classes.get(fact.local as usize).copied().unwrap_or(BOTTOM),
            };
            if class == BOTTOM {
                continue;
            }
            match fact.kind {
                K_ARG => {
                    let g = fact.a as usize;
                    let Some(slot) = self.params.get_mut(g * 6 + usize::from(fact.slot.min(5))) else { continue };
                    let joined = self.h.join(*slot, class);
                    if joined != *slot {
                        *slot = joined;
                        self.push(g as u32);
                    }
                }
                K_RETURN | K_FORWARD => {
                    let old = self.results[f as usize];
                    let joined = self.h.join(old, class);
                    if joined != old {
                        self.results[f as usize] = joined;
                        for i in 0..self.result_readers[f as usize].len() {
                            let reader = self.result_readers[f as usize][i];
                            self.push(reader);
                        }
                    }
                }
                K_STORE => {
                    let base = self.classes.get(fact.a as usize).copied().unwrap_or(BOTTOM);
                    let Some(key) = self.field(base, fact.b) else { continue };
                    let old = self.fields.get(&key).copied().unwrap_or(BOTTOM);
                    let joined = self.h.join(old, class);
                    if joined != old {
                        self.fields.insert(key, joined);
                        let readers = self.readers.get(&key).cloned().unwrap_or_default();
                        for reader in readers {
                            self.push(reader);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
