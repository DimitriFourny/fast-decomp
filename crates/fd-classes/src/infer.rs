//! The class hierarchy without RTTI: base edges inferred from code and from the vtables' shape
//! (`likely`, with the evidence), and the comparison of an inferred hierarchy with the RTTI one.
//!
//! Evidence, in the order it is trusted (`docs/internals/CLASSES.md`, "Hierarchy without RTTI"):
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

use crate::build::Ctx;
use crate::code::{Base as StoreBase, Callee, Event, Val};
use crate::{Base, ClassId, ClassIndex, EdgeEvidence, Hierarchy, Status};

/// Code bytes a function needs to count as evidence of shape.
pub const DISTINCTIVE_BYTES: u64 = 16;

/// One proposed edge: derived, base, offset → (votes, evidence).
type Votes = FxHashMap<Edge, (u32, EdgeEvidence)>;

/// (derived, base, offset).
type Edge = (ClassId, ClassId, i64);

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
    // Nothing to infer (every class with a table has its RTTI hierarchy).
    if !(0..n).any(|c| wanted(ClassId(c as u32)) && !ctx.protos[c].tables.is_empty()) {
        return vec![Vec::new(); n];
    }
    let dtor_like = destructor_like(ctx);
    let class_of = |t: u32| ctx.table_class.get(t as usize).copied().filter(|c| c.0.index() < n);

    // 1 and 2: code.
    for &(entry, first, len) in &ctx.facts.functions {
        let events = &ctx.facts.events[first as usize..(first + len) as usize];
        // Only a function that stores a table of a class without RTTI says something here.
        let relevant = events.iter().any(|e| match *e {
            Event::Store { table, .. } => class_of(table).is_some_and(|c| wanted(c.0)),
            _ => false,
        });
        if !relevant {
            continue;
        }
        let is_dtor = dtor_like.binary_search(&entry).is_ok();
        // Stores per object slot (`this + k`, `new + k`), in order.
        let mut slots: Vec<((StoreBase, i32), Vec<Stored>)> = Vec::new();
        for (i, e) in events.iter().enumerate() {
            if let Event::Store { base, offset, table, block, dom_end } = *e
                && base != StoreBase::Other
            {
                let stored = Stored { table, block, dom_end, at: i };
                match slots.iter_mut().find(|s| s.0 == (base, offset)) {
                    Some(s) => s.1.push(stored),
                    None => slots.push(((base, offset), vec![stored])),
                }
            }
        }
        // Store order: each store and the latest earlier store into the same slot whose
        // block dominates its own (on every path to it, that one came first). Stores on
        // different paths (an object built in one of several ways into one buffer) are no
        // sequence.
        for ((base, _), stores) in &slots {
            let reverse = is_dtor && *base == StoreBase::This;
            for (k, later) in stores.iter().enumerate() {
                let Some(earlier) =
                    stores[..k].iter().rev().find(|e| e.block <= later.block && later.block <= e.dom_end)
                else {
                    continue;
                };
                let (base_t, derived_t) =
                    if reverse { (later.table, earlier.table) } else { (earlier.table, later.table) };
                if let (Some((b, bo)), Some((d, d_o))) = (class_of(base_t), class_of(derived_t))
                    && b != d
                {
                    vote(&mut votes, d, b, d_o - bo, EdgeEvidence::STORE_ORDER);
                }
            }
        }
        // Structor calls: on `this + j`, or on an allocation's result before its table is
        // stored (an inlined constructor that calls the base's).
        for (i, e) in events.iter().enumerate() {
            let Event::Call { target: Callee::Function(g), arg0, .. } = *e else { continue };
            let slot = match arg0 {
                Val::This(j) => (StoreBase::This, j),
                Val::New { call, offset } => (StoreBase::New(call), offset),
                _ => continue,
            };
            // The class this function installs there: its own.
            let Some((_, stores)) = slots.iter().find(|s| s.0 == slot) else { continue };
            let own = match slot.0 {
                StoreBase::This if is_dtor => stores[0],
                StoreBase::This => stores[stores.len() - 1],
                _ => match stores.iter().rev().find(|s| s.at > i) {
                    Some(&s) => s,
                    None => continue,
                },
            };
            let Some((x, x_off)) = class_of(own.table) else { continue };
            let Some(cb) = installed_class(ctx, g, dtor_like.binary_search(&g).is_ok()) else { continue };
            if cb != x {
                vote(&mut votes, x, cb, x_off, EdgeEvidence::STRUCTOR_CALL);
            }
        }
    }
    // The destructor in a class's table: what it (or what it calls on `this`, two levels)
    // stores into `this + 0` last is an ancestor's table, the class's own when the bases'
    // stores were removed... or the class's own.
    for c in 0..n {
        let class = ClassId(c as u32);
        if !wanted(class) {
            continue;
        }
        let Some(p) = ctx.primary(class) else { continue };
        for f in ctx.entries(p) {
            use crate::build::Flags;
            let flags = ctx.flags(f);
            // A deleting destructor frees `this`; on Itanium images it returns nothing (a
            // method that returns its first argument returns a class through a slot).
            if f == 0
                || flags & Flags::FREES == 0
                || (ctx.abi == crate::build::Abi::Itanium && flags & Flags::RETURNS_THIS != 0)
            {
                continue;
            }
            let Some(last) = last_installed(ctx, f, 2) else { continue };
            if let Some((x, 0)) = class_of(last)
                && x != class
            {
                vote(&mut votes, class, x, 0, EdgeEvidence::DESTRUCTOR);
            }
        }
    }
    let mut edges = resolve(n, votes);
    let shape = Shape::new(ctx);
    descend(ctx, &shape, &mut edges);

    // 4: secondary tables.
    for c in 0..n {
        let class = ClassId(c as u32);
        if !wanted(class) {
            continue;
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

/// Code shows an ancestor, not always the direct base: a constructor that inlines its base's
/// constructor (whose vtable store the compiler dropped) and calls the grandparent's shows the
/// grandparent. So an edge D → A at offset 0 (not one only a destructor gives: that names the
/// most-base class whose store survived, often far up) moves down to a class B whose primary
/// table is at least as long as A's and no longer than D's, that inherits from A (holds one of
/// A's distinctive functions at its slot), differs from A only where D does (with tables of
/// one length: in fewer slots, and B's own edge to A comes from its constructors' calls or
/// stores), and shares with D at least one, and at least half, of its distinctive functions A
/// does not have in that slot (B's own; siblings share a few through identical-code folding):
/// the one sharing the most, when it is the only one; repeated while it moves.
fn descend(ctx: &Ctx<'_>, shape: &Shape, edges: &mut [Vec<Base>]) {
    let snapshot: Vec<Vec<Base>> = edges.to_vec();
    let is_descendant = |b: ClassId, of: ClassId| {
        let mut at = b;
        for _ in 0..64 {
            if at == of {
                return true;
            }
            match snapshot[at.index()].iter().find(|e| e.offset == Some(0)) {
                Some(e) => at = e.class,
                None => return false,
            }
        }
        false
    };
    let distinctive = |f: Option<u64>| f.is_some_and(|f| shape.holders.contains_key(&f));
    let mut candidates: Vec<ClassId> = Vec::new();
    for (d, list) in edges.iter_mut().enumerate() {
        let class = ClassId(d as u32);
        let Some(dt) = ctx.primary(class) else { continue };
        let dlen = ctx.len(dt);
        // An edge only a destructor gives names the most-base class whose store survived,
        // often far up: moving down from there lands on siblings as often as on the base.
        let Some(k) = list.iter().position(|b| {
            b.offset == Some(0) && b.status == Status::Likely && b.evidence != EdgeEvidence::DESTRUCTOR
        }) else {
            continue;
        };
        let mut a = list[k].class;
        for _ in 0..16 {
            let Some(at) = ctx.primary(a) else { break };
            let alen = ctx.len(at);
            // D's distinctive functions that A does not have there; their holders.
            candidates.clear();
            for s in 0..dlen {
                let f = ctx.entry(dt, s);
                if !distinctive(f) || (s < alen && ctx.entry(at, s) == f) {
                    continue;
                }
                if let Some((_, h)) = f.and_then(|f| shape.holders.get(&f)) {
                    candidates.extend(h.iter().copied().take(256));
                }
            }
            candidates.sort_unstable();
            candidates.dedup();
            let mut best: Option<(ClassId, usize)> = None;
            let mut tie = false;
            for &b in &candidates {
                let Some(bt) = ctx.primary(b) else { continue };
                let blen = ctx.len(bt);
                if b == class || b == a || blen < alen || blen > dlen || is_descendant(b, class) {
                    continue;
                }
                // Every slot where B differs from A, D differs from A too (D inherits B's
                // overrides or overrides them again; it never returns to A's function); with
                // tables of one length, D differs in more slots (else the direction is not
                // known: B could as well derive from D).
                let differs = |t: u32, s: u32| s >= alen || ctx.entry(t, s) != ctx.entry(at, s);
                if (0..blen).any(|s| differs(bt, s) && !differs(dt, s)) {
                    continue;
                }
                // Tables of one length: only below a class whose own base the constructors or
                // their store order give (siblings of one length that differ from their common
                // base, all found through it by their destructors, would otherwise chain).
                let by_code = snapshot[b.index()].iter().any(|e| {
                    e.offset == Some(0)
                        && e.class == a
                        && (e.evidence.contains(EdgeEvidence::STRUCTOR_CALL)
                            || e.evidence.contains(EdgeEvidence::STORE_ORDER))
                });
                if blen == dlen
                    && (!by_code
                        || (0..dlen).filter(|&s| differs(dt, s)).count()
                            <= (0..blen).filter(|&s| differs(bt, s)).count())
                {
                    continue;
                }
                // B inherits from A: by code (its own edges lead to A), or holding one of A's
                // distinctive functions.
                // B inherits from A: it holds one of A's distinctive functions at its slot (with
                // tables of one length, also B's own edges must lead to A: below).
                let inherits = (0..alen).any(|s| {
                    let f = ctx.entry(at, s);
                    distinctive(f) && f == ctx.entry(bt, s)
                });
                if !inherits {
                    continue;
                }
                let own_shared = (0..blen)
                    .filter(|&s| {
                        let f = ctx.entry(bt, s);
                        distinctive(f) && f == ctx.entry(dt, s) && (s >= alen || ctx.entry(at, s) != f)
                    })
                    .count();
                // D inherits at least half of B's own distinctive functions (siblings share a
                // few, through identical-code folding).
                let own = (0..blen)
                    .filter(|&s| {
                        let f = ctx.entry(bt, s);
                        distinctive(f) && (s >= alen || ctx.entry(at, s) != f)
                    })
                    .count();
                if own_shared == 0 || 2 * own_shared < own {
                    continue;
                }
                match best {
                    Some((_, m)) if own_shared == m => tie = true,
                    Some((_, m)) if own_shared < m => {}
                    _ => {
                        best = Some((b, own_shared));
                        tie = false;
                    }
                }
            }
            match best {
                Some((b, _)) if !tie => a = b,
                _ => break,
            }
        }
        if a != list[k].class {
            list[k].class = a;
            list[k].evidence = list[k].evidence.union(EdgeEvidence::SHAPE);
        }
    }
}

fn likely(class: ClassId, offset: i64, evidence: EdgeEvidence) -> Base {
    Base { class, offset: Some(offset), is_virtual: false, public: true, status: Status::Likely, evidence }
}

/// A table store of one function (see [`Event::Store`]).
#[derive(Clone, Copy)]
struct Stored {
    table: u32,
    block: u32,
    dom_end: u32,
    /// Index of the event.
    at: usize,
}

/// The table function `f` stores into `this + 0` last, counting the stores of the functions
/// it calls on `this` (up to `depth` levels) where it calls them.
fn last_installed(ctx: &Ctx<'_>, f: u64, depth: u32) -> Option<u32> {
    for e in ctx.facts.of(f).iter().rev() {
        match *e {
            Event::Store { base: StoreBase::This, offset: 0, table, .. } => return Some(table),
            Event::Call { target: Callee::Function(g), arg0: Val::This(0), .. } if depth > 0 && g != f => {
                if let Some(t) = last_installed(ctx, g, depth - 1) {
                    return Some(t);
                }
            }
            _ => {}
        }
    }
    None
}

/// The class whose primary table function `g` stores at its own `this + 0` (last: a
/// constructor; first: a destructor).
fn installed_class(ctx: &Ctx<'_>, g: u64, dtor: bool) -> Option<ClassId> {
    let stored: Vec<u32> = ctx
        .facts
        .of(g)
        .iter()
        .filter_map(|e| match *e {
            Event::Store { base: StoreBase::This, offset: 0, table, .. } => Some(table),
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
    let mut in_slot: Vec<u64> = ctx
        .protos
        .iter()
        .flat_map(|p| p.tables.iter())
        .flat_map(|&(_, i)| ctx.entries(i))
        .filter(|&f| f != 0)
        .collect();
    in_slot.sort_unstable();
    in_slot.dedup();
    let installs =
        |f: u64| ctx.facts.of(f).iter().any(|e| matches!(e, Event::Store { base: StoreBase::This, .. }));
    let frees = |f: u64| {
        ctx.facts.of(f).iter().any(
            |e| matches!(e, Event::Call { target, arg0: Val::This(0), .. } if ctx.funcs.is_dealloc(*target)),
        )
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
    let mut all: Vec<(Edge, (u32, EdgeEvidence))> = votes.into_iter().collect();
    all.sort_unstable_by_key(|e| e.0);
    let has = |all: &[(Edge, (u32, EdgeEvidence))], d: ClassId, b: ClassId| {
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
            let sized = program.function_at(fd_core::Va(f)).is_some_and(|id| {
                program.function(id).code_size() >= DISTINCTIVE_BYTES && !program.function(id).is_noreturn()
            });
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

    fn subobject(&self, ctx: &Ctx<'_>, c: ClassId, t: u32) -> Option<ClassId> {
        self.best(ctx, c, t, true)
    }
}

/// An inferred hierarchy against the RTTI one (same image, same class ids for the classes with
/// tables), over the classes whose hierarchy RTTI gives.
///
/// Without RTTI, a class without a vtable of its own (an abstract base whose table the linker
/// dropped, a base with no virtual function) does not exist for the inference: the best it can
/// say for a class whose direct base is such a class is the nearest ancestor that has a table.
/// So the reference is the *visible* hierarchy: each RTTI edge to a base with a table, and for
/// an edge to a base without one, the edges to its nearest ancestors with tables (non-virtual,
/// offsets added up). `strict` counts against the direct RTTI edges only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Evaluation {
    /// Direct non-virtual RTTI edges from classes with tables, and of those the ones whose base
    /// has a table.
    pub truth: u64,
    pub truth_direct_visible: u64,
    /// Edges of the visible hierarchy.
    pub visible: u64,
    /// Every RTTI edge (virtual ones and those of classes without tables included).
    pub truth_all: u64,
    pub inferred: u64,
    /// Inferred edges that are edges of the visible hierarchy (same derived class, base and
    /// offset), and of those the ones that are direct RTTI edges.
    pub correct: u64,
    pub strict: u64,
    /// Inferred edges whose base is another ancestor of the derived class.
    pub ancestor: u64,
    /// Inferred edges that are neither.
    pub wrong: u64,
    /// (correct, inferred) per evidence, in [`EdgeEvidence::NAMES`] order.
    pub by_evidence: [(u64, u64); EdgeEvidence::NAMES.len()],
}

impl Evaluation {
    pub fn precision(&self) -> f64 {
        if self.inferred == 0 { 0.0 } else { self.correct as f64 / self.inferred as f64 }
    }

    pub fn recall(&self) -> f64 {
        if self.visible == 0 { 0.0 } else { self.correct as f64 / self.visible as f64 }
    }

    /// Compares the likely edges of `inferred` (built without RTTI) with the RTTI edges of
    /// `truth`.
    pub fn compare(truth: &ClassIndex, inferred: &ClassIndex) -> Evaluation {
        let mut e = Evaluation::default();
        let n = inferred.classes().len().min(truth.classes().len());
        let has_table = |c: ClassId| !truth.tables(c).is_empty();
        let known = |c: ClassId| c.index() < n && truth.class(c).hierarchy == Hierarchy::Rtti;
        // The visible hierarchy: (derived, base, offset), sorted.
        let mut visible: Vec<(ClassId, ClassId, i64)> = Vec::new();
        for c in truth.ids() {
            if truth.class(c).hierarchy != Hierarchy::Rtti {
                continue;
            }
            e.truth_all += truth.bases(c).len() as u64;
            if !has_table(c) || c.index() >= n {
                continue;
            }
            // Through bases without tables, to the nearest ones with a table.
            let mut work: Vec<(ClassId, i64, u32)> = Vec::new();
            for b in truth.bases(c) {
                if b.is_virtual {
                    continue;
                }
                let Some(offset) = b.offset else { continue };
                e.truth += 1;
                if has_table(b.class) {
                    e.truth_direct_visible += 1;
                }
                work.push((b.class, offset, 0));
            }
            while let Some((b, offset, depth)) = work.pop() {
                if has_table(b) {
                    if b.index() < n {
                        visible.push((c, b, offset));
                    }
                    continue;
                }
                if depth >= 32 {
                    continue;
                }
                for g in truth.bases(b) {
                    if let (false, Some(o)) = (g.is_virtual, g.offset) {
                        work.push((g.class, offset.saturating_add(o), depth + 1));
                    }
                }
            }
        }
        visible.sort_unstable();
        visible.dedup();
        e.visible = visible.len() as u64;
        for c in inferred.ids().take(n) {
            if !known(c) {
                continue;
            }
            for b in inferred.bases(c) {
                if b.status != Status::Likely {
                    continue;
                }
                e.inferred += 1;
                let Some(offset) = b.offset else {
                    e.wrong += 1;
                    continue;
                };
                let right = visible.binary_search(&(c, b.class, offset)).is_ok();
                if right {
                    e.correct += 1;
                    if truth.bases(c).iter().any(|t| t.class == b.class && t.offset == b.offset) {
                        e.strict += 1;
                    }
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
