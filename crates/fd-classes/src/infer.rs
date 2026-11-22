//! The class hierarchy without RTTI: base edges inferred from code and from the vtables' shape
//! (`likely`, with the evidence), and the comparison of an inferred hierarchy with the RTTI one.
//!
//! Evidence, in the order it is trusted (`docs/CLASSES.md`, "Hierarchy without RTTI"):
//!
//! 1. **Store order.** A function that stores several vtables into the same object slot
//!    (`this + k`, or `new + k` after an allocation) runs inlined constructors (base first,
//!    own last) or destructors (own first, base last). Which one it is: a destructor sits in a
//!    vtable slot, frees `this`, or is called on `this` by such a function; anything else is
//!    taken for a constructor. Consecutive distinct tables give "the earlier (constructor) /
//!    later (destructor) table's class is a base of the other's", at the difference of their
//!    subobject offsets.
//! 2. **Structor call.** A function that stores a table of class X at `this + j` and calls, on
//!    `this + j`, a function that installs class B's primary table into its own `this`, calls
//!    B's constructor or destructor: B is X's base at X's table offset. A constructor never
//!    calls a derived class's; a member object at `this + j` gets no vtable of X there.
//! 3. **Shape**, for a class still without a primary base: the class P whose primary table is
//!    no longer, shares with it the most *distinctive* functions at equal slots (a function at
//!    one slot number everywhere, not pure, at least [`DISTINCTIVE_BYTES`] of code: folded
//!    trivial bodies are not evidence), and whose shared set contains every other candidate's.
//!    A tie claims nothing.
//! 4. **Subobject**, for a secondary table: the class whose primary table has the same length
//!    and shares the most distinctive functions with it, when unique.
//!
//! Then: an edge proposed in both directions is dropped; of several bases proposed at one
//! offset, an ancestor of another candidate is dropped, and of the rest the one with the most
//! votes is kept when it has at least twice the next one's; otherwise none.

use rustc_hash::FxHashMap;

use crate::build::{Ctx, primary_base};
use crate::code::{Base as StoreBase, Callee, Event, Val};
use crate::{Base, ClassId, ClassIndex, EdgeEvidence, Hierarchy, Status};

/// Code bytes a function needs to count as evidence of shape.
pub const DISTINCTIVE_BYTES: u64 = 16;

/// One proposed edge: derived, base, offset → (votes, evidence).
type Votes = FxHashMap<(ClassId, ClassId, i64), (u32, EdgeEvidence)>;

pub(crate) fn infer(ctx: &Ctx<'_>, hierarchy: &[Hierarchy]) -> Vec<Vec<Base>> {
    let n = ctx.protos.len();
    let wanted = |c: ClassId| hierarchy.get(c.index()).is_some_and(|&h| h != Hierarchy::Rtti);
    let mut votes: Votes = FxHashMap::default();
    let vote = |votes: &mut Votes, derived: ClassId, base: ClassId, offset: i64, e: EdgeEvidence| {
        if derived == base || offset < 0 || !wanted(derived) {
            return;
        }
        let v = votes.entry((derived, base, offset)).or_insert((0, EdgeEvidence::default()));
        v.0 += 1;
        v.1 = v.1.union(e);
    };
    let dtor_like = destructor_like(ctx);
    let class_of = |t: u32| ctx.table_class.get(t as usize).copied().filter(|c| c.0.index() < n);

    // 1 and 2: code.
    for &(entry, first, len) in &ctx.facts.functions {
        let events = &ctx.facts.events[first as usize..(first + len) as usize];
        let is_dtor = dtor_like.binary_search(&entry).is_ok();
        // Stores per (base, offset), in order.
        let mut slots: Vec<((StoreBase, i32), Vec<u32>)> = Vec::new();
        for e in events {
            if let Event::Store { base, offset, table } = *e {
                match slots.iter_mut().find(|s| s.0 == (base, offset)) {
                    Some(s) => {
                        if s.1.last() != Some(&table) {
                            s.1.push(table);
                        }
                    }
                    None => slots.push(((base, offset), vec![table])),
                }
            }
        }
        for ((base, _), tables) in &slots {
            let reverse = is_dtor && *base == StoreBase::This;
            for w in tables.windows(2) {
                let (earlier, later) = (w[0], w[1]);
                let (base_t, derived_t) = if reverse { (later, earlier) } else { (earlier, later) };
                if let (Some((b, bo)), Some((d, d_o))) = (class_of(base_t), class_of(derived_t))
                    && b != d
                {
                    vote(&mut votes, d, b, d_o - bo, EdgeEvidence::STORE_ORDER);
                }
            }
        }
        for e in events {
            let Event::Call { target: Callee::Function(g), arg0: Val::This(j), .. } = *e else { continue };
            // The class this function installs at `this + j`: its own there.
            let Some((_, tables)) = slots.iter().find(|s| s.0 == (StoreBase::This, j)) else { continue };
            let own_t = if is_dtor { tables[0] } else { tables[tables.len() - 1] };
            let Some((x, x_off)) = class_of(own_t) else { continue };
            let Some(cb) = installed_class(ctx, g, dtor_like.binary_search(&g).is_ok()) else { continue };
            if cb != x {
                vote(&mut votes, x, cb, x_off, EdgeEvidence::STRUCTOR_CALL);
            }
        }
    }
    if let Some(want) = std::env::var_os("FD_CLASSES_TRACE") {
        let want: Vec<u32> = want.to_string_lossy().split(',').filter_map(|x| x.parse().ok()).collect();
        let mut all: Vec<_> = votes.iter().filter(|(k, _)| want.contains(&k.0.0) || want.contains(&k.1.0)).collect();
        all.sort_by_key(|e| *e.0);
        eprintln!("votes: {all:?}");
    }
    let mut edges = resolve(n, votes);

    // 3 and 4: shape.
    let shape = Shape::new(ctx);
    for c in 0..n {
        let class = ClassId(c as u32);
        if !wanted(class) {
            continue;
        }
        if ctx.primary(class).is_some() && !edges[c].iter().any(|b| b.offset == Some(0)) {
            if let Some(p) = shape.parent(ctx, class, &edges) {
                edges[c].push(likely(p, 0, EdgeEvidence::SHAPE));
            }
        }
        for &(offset, t) in ctx.protos[c].tables.iter().filter(|t| t.0 != 0) {
            if edges[c].iter().any(|b| b.offset == Some(offset)) {
                continue;
            }
            if let Some(b) = shape.subobject(ctx, class, t) {
                edges[c].push(likely(b, offset, EdgeEvidence::SUBOBJECT));
            }
        }
        edges[c].sort_by_key(|b| (b.offset, b.class));
    }
    edges
}

fn likely(class: ClassId, offset: i64, evidence: EdgeEvidence) -> Base {
    Base { class, offset: Some(offset), is_virtual: false, public: true, status: Status::Likely, evidence }
}

/// The class whose primary table function `g` stores at its own `this + 0` (last: a
/// constructor; first: a destructor).
fn installed_class(ctx: &Ctx<'_>, g: u64, dtor: bool) -> Option<ClassId> {
    let stored: Vec<u32> = ctx
        .facts
        .of(g)
        .iter()
        .filter_map(|e| match *e {
            Event::Store { base: StoreBase::This, offset: 0, table } => Some(table),
            _ => None,
        })
        .collect();
    let t = if dtor { *stored.first()? } else { *stored.last()? };
    ctx.table_class.get(t as usize).filter(|c| c.1 == 0 && c.0.index() < ctx.protos.len()).map(|c| c.0)
}

/// Functions taken for destructors without a hierarchy: a vtable slot's function that stores a
/// vtable into `this`, a function that frees `this`, and what such a slot function calls on
/// `this`. Sorted entries.
fn destructor_like(ctx: &Ctx<'_>) -> Vec<u64> {
    let mut in_slot: Vec<u64> =
        ctx.protos.iter().flat_map(|p| p.tables.iter()).flat_map(|&(_, i)| ctx.entries(i)).filter(|&f| f != 0).collect();
    in_slot.sort_unstable();
    in_slot.dedup();
    let installs = |f: u64| ctx.facts.of(f).iter().any(|e| matches!(e, Event::Store { base: StoreBase::This, .. }));
    let frees = |f: u64| {
        ctx.facts.of(f).iter().any(|e| matches!(e, Event::Call { target, arg0: Val::This(0), .. } if ctx.funcs.is_dealloc(*target)))
    };
    let mut out: Vec<u64> = Vec::new();
    for &(entry, _, _) in &ctx.facts.functions {
        let slot = in_slot.binary_search(&entry).is_ok();
        if (slot && installs(entry)) || frees(entry) {
            out.push(entry);
            if slot {
                for e in ctx.facts.of(entry) {
                    if let Event::Call { target: Callee::Function(x), arg0: Val::This(0), .. } = *e {
                        out.push(x);
                    }
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The edges the votes support (see the module documentation).
fn resolve(n: usize, votes: Votes) -> Vec<Vec<Base>> {
    let mut all: Vec<((ClassId, ClassId, i64), (u32, EdgeEvidence))> = votes.into_iter().collect();
    all.sort_unstable_by_key(|e| e.0);
    let has = |all: &[((ClassId, ClassId, i64), (u32, EdgeEvidence))], d: ClassId, b: ClassId| {
        let i = all.partition_point(|e| e.0.0 < d);
        all[i..].iter().take_while(|e| e.0.0 == d).any(|e| e.0.1 == b)
    };
    let kept: Vec<_> = all.iter().filter(|e| !has(&all, e.0.1, e.0.0)).copied().collect();
    let mut edges: Vec<Vec<Base>> = vec![Vec::new(); n];
    // Per (derived, offset).
    let mut i = 0;
    while i < kept.len() {
        let (d, _, offset) = kept[i].0;
        let mut j = i;
        while j < kept.len() && kept[j].0.0 == d && kept[j].0.2 == offset {
            j += 1;
        }
        let group = &kept[i..j];
        i = j;
        // An ancestor of another candidate (by the candidates' own votes) is not the direct
        // base.
        let ancestor = |a: ClassId| group.iter().any(|g| g.0.1 != a && has(&kept, g.0.1, a));
        let mut rest: Vec<_> = group.iter().filter(|g| !ancestor(g.0.1)).collect();
        rest.sort_by_key(|g| std::cmp::Reverse(g.1.0));
        let pick = match rest.as_slice() {
            [one] => Some(*one),
            [a, b, ..] if a.1.0 >= 2 * b.1.0 => Some(*a),
            _ => None,
        };
        if let Some(&((d, b, offset), (_, evidence))) = pick
            && d.index() < n
        {
            edges[d.index()].push(likely(b, offset, evidence));
        }
    }
    edges
}

/// The distinctive functions of the primary tables, and which classes hold each.
struct Shape {
    /// Function → (slot, the classes whose primary table has it there), for distinctive ones.
    holders: FxHashMap<u64, (u32, Vec<ClassId>)>,
}

impl Shape {
    fn new(ctx: &Ctx<'_>) -> Shape {
        let program = ctx.input.program;
        let mut slot_of: FxHashMap<u64, Option<u32>> = FxHashMap::default();
        let mut holders: FxHashMap<u64, (u32, Vec<ClassId>)> = FxHashMap::default();
        for (c, p) in ctx.protos.iter().enumerate() {
            for &(offset, i) in &p.tables {
                for (s, f) in ctx.entries(i).enumerate() {
                    let s = s as u32;
                    let entry = slot_of.entry(f).or_insert(Some(s));
                    if *entry != Some(s) {
                        *entry = None;
                    }
                    if offset == 0 {
                        holders.entry(f).or_insert((s, Vec::new())).1.push(ClassId(c as u32));
                    }
                }
            }
        }
        holders.retain(|&f, _| {
            let sized = program
                .function_at(fd_core::Va(f))
                .is_some_and(|id| program.function(id).code_size() >= DISTINCTIVE_BYTES && !program.function(id).is_noreturn());
            f != 0 && sized && slot_of.get(&f).is_some_and(|s| s.is_some())
        });
        Shape { holders }
    }

    /// The distinctive functions class `c`'s table `t` shares with class `p`'s primary table.
    fn shared(&self, ctx: &Ctx<'_>, t: u32, p: ClassId, out: &mut Vec<u32>) {
        out.clear();
        for (s, f) in ctx.entries(t).enumerate() {
            if let Some((_, holders)) = self.holders.get(&f)
                && holders.binary_search(&p).is_ok()
            {
                out.push(s as u32);
            }
        }
    }

    /// Candidates for a table of `len` slots: the classes holding its distinctive functions,
    /// with primary tables of at most (or exactly) `len` slots.
    /// A parent's primary table is shorter (a class of the same length can as well be a child
    /// that adds nothing: no direction); a subobject's has the same length.
    fn candidates(&self, ctx: &Ctx<'_>, c: ClassId, t: u32, exact: bool) -> Vec<ClassId> {
        let len = ctx.len(t);
        let fits = |p: ClassId| {
            p != c
                && ctx.primary(p).is_some_and(|pt| {
                    let plen = ctx.len(pt);
                    if exact { plen == len } else { plen < len }
                })
        };
        // The deepest shared slot that a fitting class holds is the most selective.
        let entries: Vec<u64> = ctx.entries(t).collect();
        for &f in entries.iter().rev() {
            let Some((_, holders)) = self.holders.get(&f) else { continue };
            let mut out: Vec<ClassId> = holders.iter().copied().filter(|&p| fits(p)).collect();
            if !out.is_empty() {
                out.truncate(512);
                return out;
            }
        }
        Vec::new()
    }

    fn best(&self, ctx: &Ctx<'_>, c: ClassId, t: u32, exact: bool) -> Option<ClassId> {
        let candidates = self.candidates(ctx, c, t, exact);
        let mut sets: Vec<(ClassId, Vec<u32>)> = Vec::with_capacity(candidates.len());
        let mut scratch = Vec::new();
        for p in candidates {
            self.shared(ctx, t, p, &mut scratch);
            if !scratch.is_empty() {
                sets.push((p, scratch.clone()));
            }
        }
        let top = sets.iter().map(|s| s.1.len()).max()?;
        let tops: Vec<&(ClassId, Vec<u32>)> = sets.iter().filter(|s| s.1.len() == top).collect();
        let [(winner, set)] = tops.as_slice() else { return None };
        let contains_all = sets.iter().all(|(_, other)| other.iter().all(|s| set.binary_search(s).is_ok()));
        contains_all.then_some(*winner)
    }

    fn parent(&self, ctx: &Ctx<'_>, c: ClassId, edges: &[Vec<Base>]) -> Option<ClassId> {
        let t = ctx.primary(c)?;
        let p = self.best(ctx, c, t, false)?;
        // Not one of its own descendants.
        let mut at = p;
        for _ in 0..64 {
            if at == c {
                return None;
            }
            match primary_base(ctx, edges, at) {
                Some(b) => at = b,
                None => break,
            }
        }
        Some(p)
    }

    fn subobject(&self, ctx: &Ctx<'_>, c: ClassId, t: u32) -> Option<ClassId> {
        self.best(ctx, c, t, true)
    }
}

/// An inferred hierarchy against the RTTI one (same image, same class ids for the classes with
/// tables): per direct base edge of the RTTI, whether the inference found it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Evaluation {
    /// Direct non-virtual base edges of the RTTI hierarchy between classes with tables.
    pub truth: u64,
    /// Of those, edges to a base that has a vtable of its own (what the inference can see).
    pub truth_visible: u64,
    /// Every RTTI edge, including those to bases without a table.
    pub truth_all: u64,
    pub inferred: u64,
    /// Inferred edges that are RTTI edges (same derived class, base and offset).
    pub correct: u64,
    /// Inferred edges whose base is an ancestor of the derived class, but not a direct one.
    pub ancestor: u64,
    /// Inferred edges that are neither.
    pub wrong: u64,
    /// Correct / inferred per evidence: store order, structor call, shape, subobject.
    pub by_evidence: [(u64, u64); 4],
}

impl Evaluation {
    pub fn precision(&self) -> f64 {
        if self.inferred == 0 { 0.0 } else { self.correct as f64 / self.inferred as f64 }
    }

    pub fn recall(&self) -> f64 {
        if self.truth_visible == 0 { 0.0 } else { self.correct as f64 / self.truth_visible as f64 }
    }

    /// Compares the likely edges of `inferred` (built without RTTI) with the RTTI edges of
    /// `truth`, over the classes whose hierarchy RTTI gives.
    pub fn compare(truth: &ClassIndex, inferred: &ClassIndex) -> Evaluation {
        let mut e = Evaluation::default();
        let n = inferred.classes().len().min(truth.classes().len());
        let has_table = |c: ClassId| !truth.tables(c).is_empty();
        let known = |c: ClassId| c.index() < n && truth.class(c).hierarchy == Hierarchy::Rtti;
        for c in truth.ids() {
            if truth.class(c).hierarchy != Hierarchy::Rtti {
                continue;
            }
            for b in truth.bases(c) {
                e.truth_all += 1;
                if b.is_virtual || c.index() >= n {
                    continue;
                }
                if has_table(c) {
                    e.truth += 1;
                    if has_table(b.class) && b.class.index() < n {
                        e.truth_visible += 1;
                    }
                }
            }
        }
        for c in inferred.ids().take(n) {
            if !known(c) {
                continue;
            }
            for b in inferred.bases(c) {
                if b.status != Status::Likely {
                    continue;
                }
                e.inferred += 1;
                let right = truth.bases(c).iter().any(|t| t.class == b.class && t.offset == b.offset);
                if right {
                    e.correct += 1;
                } else if truth.base_offset(c, b.class).is_some() {
                    e.ancestor += 1;
                } else {
                    e.wrong += 1;
                }
                for (k, &(ev, _)) in EdgeEvidence::NAMES.iter().enumerate() {
                    if b.evidence.contains(ev) {
                        e.by_evidence[k].1 += 1;
                        if right {
                            e.by_evidence[k].0 += 1;
                        }
                    }
                }
            }
        }
        e
    }
}
