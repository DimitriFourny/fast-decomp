//! Bottom-up scheduling over the direct call graph.
//!
//! Functions are grouped into the strongly connected components of `Program::callees`
//! (recursion and mutual recursion). A component becomes *ready* when every component it calls
//! is done; ready components run in parallel. So every function is processed after all of its
//! callees outside its own component, whatever the number of threads, which is what makes a
//! callee's summary available to its callers deterministically.

use std::sync::atomic::{AtomicU32, Ordering};

use fd_discover::{FuncId, Program};

/// The component graph of (a callee-closed subset of) a program.
pub struct Schedule {
    /// Component of each function; `u32::MAX` for a function outside the subset.
    scc_of: Vec<u32>,
    /// Members of component `c`: `members[member_start[c]..member_start[c + 1]]`, by address.
    member_start: Vec<u32>,
    members: Vec<FuncId>,
    /// Components that call component `c` (each once), same layout.
    dependent_start: Vec<u32>,
    dependents: Vec<u32>,
    /// Number of distinct components component `c` calls.
    dependencies: Vec<u32>,
}

const OUTSIDE: u32 = u32::MAX;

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
        let scc_of = tarjan(program, included);
        let count = scc_of.iter().filter(|&&c| c != OUTSIDE).map(|&c| c + 1).max().unwrap_or(0) as usize;
        // Members: functions are visited by increasing id, so each component's list is in
        // address order.
        let mut member_start = vec![0u32; count + 1];
        for &c in scc_of.iter().filter(|&&c| c != OUTSIDE) {
            member_start[c as usize + 1] += 1;
        }
        for c in 0..count {
            member_start[c + 1] += member_start[c];
        }
        let mut fill = member_start.clone();
        let mut members = vec![FuncId::from_u32(0); member_start[count] as usize];
        for (f, &c) in scc_of.iter().enumerate() {
            if c != OUTSIDE {
                members[fill[c as usize] as usize] = FuncId::from_u32(f as u32);
                fill[c as usize] += 1;
            }
        }
        // Component edges (caller component, callee component), deduplicated.
        let mut edges: Vec<(u32, u32)> = Vec::new();
        for (f, &c) in scc_of.iter().enumerate() {
            if c == OUTSIDE {
                continue;
            }
            for edge in program.callees(FuncId::from_u32(f as u32)) {
                let d = scc_of[edge.function().index()];
                debug_assert_ne!(d, OUTSIDE, "the subset is not closed under callees");
                if d != c && d != OUTSIDE {
                    edges.push((d, c));
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        let mut dependencies = vec![0u32; count];
        let mut dependent_start = vec![0u32; count + 1];
        for &(callee, caller) in &edges {
            dependencies[caller as usize] += 1;
            dependent_start[callee as usize + 1] += 1;
        }
        for c in 0..count {
            dependent_start[c + 1] += dependent_start[c];
        }
        let dependents = edges.iter().map(|&(_, caller)| caller).collect();
        Schedule { scc_of, member_start, members, dependent_start, dependents, dependencies }
    }

    pub fn num_components(&self) -> usize {
        self.dependencies.len()
    }

    /// Functions in the schedule.
    pub fn num_functions(&self) -> usize {
        self.members.len()
    }

    /// The component of `f`, `None` when `f` is not in the schedule.
    pub fn component_of(&self, f: FuncId) -> Option<u32> {
        self.scc_of.get(f.index()).copied().filter(|&c| c != OUTSIDE)
    }

    /// The members of component `c` in address order.
    pub fn members(&self, c: u32) -> &[FuncId] {
        let c = c as usize;
        &self.members[self.member_start[c] as usize..self.member_start[c + 1] as usize]
    }

    fn dependents(&self, c: u32) -> &[u32] {
        let c = c as usize;
        &self.dependents[self.dependent_start[c] as usize..self.dependent_start[c + 1] as usize]
    }

    /// The longest chain of components through the call graph, component `c` weighing
    /// `cost(c)`: the least time a run can take with unlimited threads when a component holds
    /// up its callers for all of its cost.
    pub fn critical_path(&self, cost: impl Fn(u32) -> u64) -> u64 {
        // Components are numbered callees first, so one pass in number order suffices.
        let mut start = vec![0u64; self.num_components()];
        let mut longest = 0;
        for c in 0..self.num_components() as u32 {
            let end = start[c as usize] + cost(c);
            longest = longest.max(end);
            for &dependent in self.dependents(c) {
                start[dependent as usize] = start[dependent as usize].max(end);
            }
        }
        longest
    }

    /// Runs `work(f, publish)` once per function `f` of the schedule, in parallel on `pool`.
    /// A function starts once every component its component calls is *released*; `work` calls
    /// `publish` when `f`'s summary is out (structuring and text do not hold up the callers),
    /// or `publish` happens when `work` returns. A component is released when all its members
    /// have published. The members of one component (a call-graph cycle) run in parallel: they
    /// see each other's summaries as unknown, so none waits for another. Returns when all are
    /// done.
    pub fn execute<F>(&self, pool: &rayon::ThreadPool, work: F)
    where
        F: Fn(FuncId, &mut dyn FnMut()) + Sync,
    {
        let waiting: Vec<AtomicU32> = self.dependencies.iter().map(|&d| AtomicU32::new(d)).collect();
        let unpublished: Vec<AtomicU32> =
            (0..self.num_components() as u32).map(|c| AtomicU32::new(self.members(c).len() as u32)).collect();
        let run = Run { schedule: self, waiting: &waiting, unpublished: &unpublished, work: &work };
        pool.scope(|scope| {
            for (c, &d) in self.dependencies.iter().enumerate() {
                if d == 0 {
                    run.start(scope, c as u32);
                }
            }
        });
        debug_assert!(waiting.iter().all(|r| r.load(Ordering::Relaxed) == 0));
        debug_assert!(unpublished.iter().all(|r| r.load(Ordering::Relaxed) == 0));
    }
}

struct Run<'a, F> {
    schedule: &'a Schedule,
    /// Per component: dependencies not released yet.
    waiting: &'a [AtomicU32],
    /// Per component: members whose summary is not published yet.
    unpublished: &'a [AtomicU32],
    work: &'a F,
}

impl<'a, F: Fn(FuncId, &mut dyn FnMut()) + Sync> Run<'a, F> {
    /// Spawns one task per member of the ready component `c`.
    fn start<'s>(&'s self, scope: &rayon::Scope<'s>, c: u32) {
        for &member in self.schedule.members(c) {
            scope.spawn(move |scope| self.function(scope, c, member));
        }
    }

    fn function<'s>(&'s self, scope: &rayon::Scope<'s>, c: u32, f: FuncId) {
        let mut published = false;
        let mut publish = || {
            if !published {
                published = true;
                self.published(scope, c);
            }
        };
        (self.work)(f, &mut publish);
        publish();
    }

    fn published<'s>(&'s self, scope: &rayon::Scope<'s>, c: u32) {
        // `AcqRel` on both counters orders every published summary of `c` before the reads of
        // the functions it makes ready.
        if self.unpublished[c as usize].fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        for &dependent in self.schedule.dependents(c) {
            if self.waiting[dependent as usize].fetch_sub(1, Ordering::AcqRel) == 1 {
                self.start(scope, dependent);
            }
        }
    }
}

/// Strongly connected components of the included functions, numbered so that every component
/// is numbered after the components it calls (Tarjan's order), without recursion.
fn tarjan(program: &Program, included: &[bool]) -> Vec<u32> {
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
            if let Some(edge) = callees.get(*position as usize) {
                *position += 1;
                let w = edge.function().index();
                if !included[w] {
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
