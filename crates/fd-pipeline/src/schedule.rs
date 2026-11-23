//! Bottom-up scheduling over the direct call graph.
//!
//! Functions are grouped into the strongly connected components of `Program::callees`
//! (recursion and mutual recursion). A call from one member of a component to another keeps the
//! ABI's defaults (premise P1 for a direct callee in the caller's own component, ARCHITECTURE.md); a
//! *tail call* needs its target's summary (INTERFACE.md section 2). So each component is cut
//! further into *units*: the strongly connected components of its inner tail calls. A unit is
//! *ready* when every unit it calls or tail-calls is done, other than the units of its own
//! component that it only calls; ready units run in parallel. A unit of one member is processed
//! once; the members of a *tail cycle* (a unit of several members, or one that tail-calls
//! itself) take part in a fixpoint over their summaries, in rounds (`Pass::Round`), then are
//! processed once more for good (`Pass::Final`). Every function is processed after all of its
//! callees outside its own component and all its tail callees outside its own unit, whatever the
//! number of threads, which is what makes their summaries available deterministically.

use std::sync::atomic::{AtomicU32, Ordering};

use fd_discover::{CallEdge, FuncId, Program};

/// Groups of functions (components or units) by number, each in address order.
struct Groups {
    /// Members of group `g`: `members[start[g]..start[g + 1]]`.
    start: Vec<u32>,
    members: Vec<FuncId>,
}

impl Groups {
    fn of(group_of: &[u32]) -> Groups {
        let count = group_of.iter().filter(|&&g| g != OUTSIDE).map(|&g| g + 1).max().unwrap_or(0) as usize;
        let mut start = vec![0u32; count + 1];
        for &g in group_of.iter().filter(|&&g| g != OUTSIDE) {
            start[g as usize + 1] += 1;
        }
        for g in 0..count {
            start[g + 1] += start[g];
        }
        // Functions are visited by increasing id, so each group's list is in address order.
        let mut fill = start.clone();
        let mut members = vec![FuncId::from_u32(0); start[count] as usize];
        for (f, &g) in group_of.iter().enumerate() {
            if g != OUTSIDE {
                members[fill[g as usize] as usize] = FuncId::from_u32(f as u32);
                fill[g as usize] += 1;
            }
        }
        Groups { start, members }
    }

    fn len(&self) -> usize {
        self.start.len() - 1
    }

    fn members(&self, g: u32) -> &[FuncId] {
        let g = g as usize;
        &self.members[self.start[g] as usize..self.start[g + 1] as usize]
    }
}

/// The component and unit graphs of (a callee-closed subset of) a program.
pub struct Schedule {
    /// Component of each function; `u32::MAX` for a function outside the subset.
    scc_of: Vec<u32>,
    components: Groups,
    /// Component `c` is a cycle: more than one member, or a member that calls itself.
    cyclic: Vec<bool>,
    /// Unit of each function; `u32::MAX` outside the subset.
    unit_of: Vec<u32>,
    units: Groups,
    /// Unit `u` is a tail cycle: more than one member, or a member that tail-calls itself.
    tail_cycle: Vec<bool>,
    /// Units that depend on unit `u` (each once), same layout as `Groups`.
    dependent_start: Vec<u32>,
    dependents: Vec<u32>,
    /// Number of distinct units unit `u` depends on.
    dependencies: Vec<u32>,
}

const OUTSIDE: u32 = u32::MAX;

/// What one execution of the work does with a function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pass {
    /// Round `n` (from 1) of a tail cycle's fixpoint: the summary only, for the next round.
    Round(u32),
    /// The function's processing for good: its summary is published.
    Final,
}

impl Schedule {
    /// The schedule of every function of `program`.
    pub fn all(program: &Program) -> Schedule {
        Schedule::build(program, &vec![true; program.num_functions()])
    }

    /// The schedule of `roots` and every function they reach through direct calls.
    pub fn closure(program: &Program, roots: &[FuncId]) -> Schedule {
        let mut included = vec![false; program.num_functions()];
        let mut stack: Vec<FuncId> = Vec::new();
        for &root in roots {
            if !included[root.index()] {
                included[root.index()] = true;
                stack.push(root);
            }
        }
        while let Some(f) = stack.pop() {
            for edge in program.callees(f) {
                let callee = edge.function();
                if !included[callee.index()] {
                    included[callee.index()] = true;
                    stack.push(callee);
                }
            }
        }
        Schedule::build(program, &included)
    }

    fn build(program: &Program, included: &[bool]) -> Schedule {
        let scc_of = tarjan(program, included, |_, _| true);
        // A unit depends on what its members call outside their component and on what they
        // tail-call: the components of those edges are the units.
        let depends =
            |f: u32, edge: CallEdge| edge.is_tail() || scc_of[f as usize] != scc_of[edge.function().index()];
        let unit_of = tarjan(program, included, depends);
        let components = Groups::of(&scc_of);
        let units = Groups::of(&unit_of);
        let mut cyclic: Vec<bool> =
            (0..components.len() as u32).map(|c| components.members(c).len() > 1).collect();
        let mut tail_cycle: Vec<bool> = (0..units.len() as u32).map(|u| units.members(u).len() > 1).collect();
        // Unit edges (callee unit, caller unit), deduplicated.
        let mut edges: Vec<(u32, u32)> = Vec::new();
        for (f, &u) in unit_of.iter().enumerate() {
            if u == OUTSIDE {
                continue;
            }
            for &edge in program.callees(FuncId::from_u32(f as u32)) {
                let g = edge.function().index();
                debug_assert_ne!(unit_of[g], OUTSIDE, "the subset is not closed under callees");
                if unit_of[g] == OUTSIDE {
                    continue;
                }
                if scc_of[g] == scc_of[f] {
                    cyclic[scc_of[f] as usize] = true;
                }
                if !depends(f as u32, edge) {
                    continue;
                }
                if unit_of[g] == u {
                    tail_cycle[u as usize] = true;
                } else {
                    edges.push((unit_of[g], u));
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        let count = units.len();
        let mut dependencies = vec![0u32; count];
        let mut dependent_start = vec![0u32; count + 1];
        for &(callee, caller) in &edges {
            dependencies[caller as usize] += 1;
            dependent_start[callee as usize + 1] += 1;
        }
        for u in 0..count {
            dependent_start[u + 1] += dependent_start[u];
        }
        let dependents = edges.iter().map(|&(_, caller)| caller).collect();
        Schedule {
            scc_of,
            components,
            cyclic,
            unit_of,
            units,
            tail_cycle,
            dependent_start,
            dependents,
            dependencies,
        }
    }

    pub fn num_components(&self) -> usize {
        self.components.len()
    }

    /// Functions in the schedule.
    pub fn num_functions(&self) -> usize {
        self.units.members.len()
    }

    /// The component of `f`, `None` when `f` is not in the schedule.
    pub fn component_of(&self, f: FuncId) -> Option<u32> {
        self.scc_of.get(f.index()).copied().filter(|&c| c != OUTSIDE)
    }

    /// Whether component `c` is a cycle of the call graph (several members, or recursion).
    pub fn is_cyclic(&self, c: u32) -> bool {
        self.cyclic.get(c as usize).copied().unwrap_or(false)
    }

    /// The members of component `c` in address order.
    pub fn members(&self, c: u32) -> &[FuncId] {
        self.components.members(c)
    }

    pub fn num_units(&self) -> usize {
        self.units.len()
    }

    /// The unit of `f`, `None` when `f` is not in the schedule.
    pub fn unit_of(&self, f: FuncId) -> Option<u32> {
        self.unit_of.get(f.index()).copied().filter(|&u| u != OUTSIDE)
    }

    /// The members of unit `u` in address order.
    pub fn unit_members(&self, u: u32) -> &[FuncId] {
        self.units.members(u)
    }

    /// Whether unit `u` is a tail cycle (its members' summaries are a fixpoint).
    pub fn is_tail_cycle(&self, u: u32) -> bool {
        self.tail_cycle.get(u as usize).copied().unwrap_or(false)
    }

    fn dependents(&self, u: u32) -> &[u32] {
        let u = u as usize;
        &self.dependents[self.dependent_start[u] as usize..self.dependent_start[u + 1] as usize]
    }

    /// The longest chain of units through the dependencies, unit `u` weighing `cost(u)`: the
    /// least time a run can take with unlimited threads when a unit holds up its dependents
    /// for all of its cost.
    pub fn critical_path(&self, cost: impl Fn(u32) -> u64) -> u64 {
        // Units are numbered dependencies first, so one pass in number order suffices.
        let mut start = vec![0u64; self.num_units()];
        let mut longest = 0;
        for u in 0..self.num_units() as u32 {
            let end = start[u as usize] + cost(u);
            longest = longest.max(end);
            for &dependent in self.dependents(u) {
                start[dependent as usize] = start[dependent as usize].max(end);
            }
        }
        longest
    }

    /// Runs `work(f, pass, publish)` for every function `f` of the schedule, in parallel on
    /// `pool`. A unit starts once every unit it depends on is *released*. A unit of one member
    /// runs its `Pass::Final` at once. A tail cycle runs `Pass::Round(1)` for every member; when
    /// all of a round's members are done, `settle(unit, round)` says whether another round is
    /// wanted (`true`: `Pass::Round(round + 1)` for every member) or the final pass follows.
    /// `work` calls `publish` in its final pass when the summary is out (structuring and text do
    /// not hold up the callers), or `publish` happens when `work` returns. A unit is released
    /// when all its members have published. Returns when all are done.
    pub fn execute<W, S>(&self, pool: &rayon::ThreadPool, work: W, settle: S)
    where
        W: Fn(FuncId, Pass, &mut dyn FnMut()) + Sync,
        S: Fn(u32, u32) -> bool + Sync,
    {
        let count = self.num_units();
        let waiting: Vec<AtomicU32> = self.dependencies.iter().map(|&d| AtomicU32::new(d)).collect();
        let unpublished: Vec<AtomicU32> =
            (0..count as u32).map(|u| AtomicU32::new(self.unit_members(u).len() as u32)).collect();
        let in_round: Vec<AtomicU32> = (0..count).map(|_| AtomicU32::new(0)).collect();
        let run = Run {
            schedule: self,
            waiting: &waiting,
            unpublished: &unpublished,
            in_round: &in_round,
            work: &work,
            settle: &settle,
        };
        pool.scope(|scope| {
            for (u, &d) in self.dependencies.iter().enumerate() {
                if d == 0 {
                    run.start(scope, u as u32);
                }
            }
        });
        debug_assert!(waiting.iter().all(|r| r.load(Ordering::Relaxed) == 0));
        debug_assert!(unpublished.iter().all(|r| r.load(Ordering::Relaxed) == 0));
    }

    /// The same as [`execute`](Self::execute) on the calling thread, unit by unit in number
    /// order (dependencies first). `publish` is a no-op: nothing waits.
    pub fn execute_here<W, S>(&self, work: W, settle: S)
    where
        W: Fn(FuncId, Pass, &mut dyn FnMut()),
        S: Fn(u32, u32) -> bool,
    {
        for u in 0..self.num_units() as u32 {
            if self.is_tail_cycle(u) {
                let mut round = 1;
                loop {
                    for &member in self.unit_members(u) {
                        work(member, Pass::Round(round), &mut || {});
                    }
                    if !settle(u, round) {
                        break;
                    }
                    round += 1;
                }
            }
            for &member in self.unit_members(u) {
                work(member, Pass::Final, &mut || {});
            }
        }
    }
}

struct Run<'a, W, S> {
    schedule: &'a Schedule,
    /// Per unit: dependencies not released yet.
    waiting: &'a [AtomicU32],
    /// Per unit: members whose summary is not published yet.
    unpublished: &'a [AtomicU32],
    /// Per unit: members of the current round not done yet.
    in_round: &'a [AtomicU32],
    work: &'a W,
    settle: &'a S,
}

impl<'a, W, S> Run<'a, W, S>
where
    W: Fn(FuncId, Pass, &mut dyn FnMut()) + Sync,
    S: Fn(u32, u32) -> bool + Sync,
{
    /// Starts the ready unit `u`.
    fn start<'s>(&'s self, scope: &rayon::Scope<'s>, u: u32) {
        if self.schedule.is_tail_cycle(u) {
            self.round(scope, u, 1);
        } else {
            self.finally(scope, u);
        }
    }

    /// Spawns round `round` of every member of the tail cycle `u`.
    fn round<'s>(&'s self, scope: &rayon::Scope<'s>, u: u32, round: u32) {
        let members = self.schedule.unit_members(u);
        self.in_round[u as usize].store(members.len() as u32, Ordering::Release);
        for &member in members {
            scope.spawn(move |scope| {
                (self.work)(member, Pass::Round(round), &mut || {});
                // `AcqRel`: every member's round result is written before `settle` reads it.
                if self.in_round[u as usize].fetch_sub(1, Ordering::AcqRel) == 1 {
                    if (self.settle)(u, round) {
                        self.round(scope, u, round + 1);
                    } else {
                        self.finally(scope, u);
                    }
                }
            });
        }
    }

    /// Spawns the final pass of every member of unit `u`.
    fn finally<'s>(&'s self, scope: &rayon::Scope<'s>, u: u32) {
        for &member in self.schedule.unit_members(u) {
            scope.spawn(move |scope| self.function(scope, u, member));
        }
    }

    fn function<'s>(&'s self, scope: &rayon::Scope<'s>, u: u32, f: FuncId) {
        let mut published = false;
        let mut publish = || {
            if !published {
                published = true;
                self.published(scope, u);
            }
        };
        (self.work)(f, Pass::Final, &mut publish);
        publish();
    }

    fn published<'s>(&'s self, scope: &rayon::Scope<'s>, u: u32) {
        // `AcqRel` on both counters orders every published summary of `u` before the reads of
        // the functions it makes ready.
        if self.unpublished[u as usize].fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        for &dependent in self.schedule.dependents(u) {
            if self.waiting[dependent as usize].fetch_sub(1, Ordering::AcqRel) == 1 {
                self.start(scope, dependent);
            }
        }
    }
}

/// Strongly connected components of the included functions over the call-graph edges `keep`
/// accepts, numbered so that every component is numbered after the components it reaches
/// (Tarjan's order), without recursion.
fn tarjan(program: &Program, included: &[bool], keep: impl Fn(u32, CallEdge) -> bool) -> Vec<u32> {
    let n = included.len();
    const UNVISITED: u32 = u32::MAX;
    let mut index = vec![UNVISITED; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut scc_of = vec![OUTSIDE; n];
    let mut stack: Vec<u32> = Vec::new();
    // (function, position in its callee list)
    let mut frames: Vec<(u32, u32)> = Vec::new();
    let mut next_index = 0u32;
    let mut next_scc = 0u32;
    for root in 0..n {
        if !included[root] || index[root] != UNVISITED {
            continue;
        }
        frames.push((root as u32, 0));
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root as u32);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut position)) = frames.last_mut() {
            let callees = program.callees(FuncId::from_u32(v));
            if let Some(&edge) = callees.get(*position as usize) {
                *position += 1;
                let w = edge.function().index();
                if !included[w] || !keep(v, edge) {
                    continue;
                }
                if index[w] == UNVISITED {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(w as u32);
                    on_stack[w] = true;
                    frames.push((w as u32, 0));
                } else if on_stack[w] {
                    low[v as usize] = low[v as usize].min(index[w]);
                }
                continue;
            }
            frames.pop();
            let v = v as usize;
            if let Some(&(parent, _)) = frames.last() {
                low[parent as usize] = low[parent as usize].min(low[v]);
            }
            if low[v] == index[v] {
                while let Some(w) = stack.pop() {
                    on_stack[w as usize] = false;
                    scc_of[w as usize] = next_scc;
                    if w as usize == v {
                        break;
                    }
                }
                next_scc += 1;
            }
        }
    }
    scc_of
}
