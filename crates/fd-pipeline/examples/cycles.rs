//! Call-graph cycles and the tail calls inside them: what the summaries of a cycle's members
//! cannot know about each other (INTERFACE.md section 2).
//!
//! `cargo run --release -p fd-pipeline --example cycles -- FILE [--jobs N]`

use fd_pipeline::{FuncId, Schedule};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: cycles FILE [--jobs N]");
        std::process::exit(2);
    };
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1));
    let jobs = value("--jobs").and_then(|v| v.parse().ok()).unwrap_or(0);
    let options = fd_pipeline::Options { jobs, ..Default::default() };
    let session = fd_pipeline::open(path, &options).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(2);
    });
    let program = session.program();
    let schedule = Schedule::all(program);
    let n = program.num_functions();
    let comp = |f: FuncId| schedule.component_of(f);
    let (mut cyc_components, mut cyc_functions, mut largest) = (0, 0, 0);
    for c in 0..schedule.num_components() as u32 {
        if schedule.is_cyclic(c) {
            cyc_components += 1;
            cyc_functions += schedule.members(c).len();
            largest = largest.max(schedule.members(c).len());
        }
    }
    // Edges inside components.
    let (mut calls, mut tails) = (0, 0);
    let mut succ: Vec<Vec<u32>> = vec![Vec::new(); n];
    for f in 0..n as u32 {
        let id = FuncId::from_u32(f);
        for edge in program.callees(id) {
            if comp(edge.function()) != comp(id) {
                continue;
            }
            if edge.is_tail() {
                tails += 1;
                succ[f as usize].push(edge.function().index() as u32);
            } else {
                calls += 1;
            }
        }
    }
    // Strongly connected components of the tail edges inside components.
    let scc = tarjan(&succ);
    let mut size = vec![0usize; n];
    for &s in &scc {
        size[s as usize] += 1;
    }
    let mut in_tail_cycle = 0;
    let mut cycle_edges = 0;
    let mut tail_cycles = 0;
    let mut largest_tail = 0;
    for f in 0..n {
        let self_loop = succ[f].contains(&(f as u32));
        let cyclic = size[scc[f] as usize] > 1 || self_loop;
        if cyclic {
            in_tail_cycle += 1;
        }
        cycle_edges += succ[f].iter().filter(|&&g| scc[g as usize] == scc[f]).count();
    }
    for (s, &k) in size.iter().enumerate() {
        if k > 1 {
            tail_cycles += 1;
            largest_tail = largest_tail.max(k);
        }
        let _ = s;
    }
    let self_tail = (0..n).filter(|&f| succ[f].contains(&(f as u32))).count();
    // The members of tail cycles: how discovery found them, and how many functions call or jump
    // to them (one jumper and no call: what the fragment rule could merge).
    let mut by_source = std::collections::BTreeMap::new();
    let (mut one_jumper, mut called) = (0, 0);
    for f in 0..n {
        let in_cycle = size[scc[f] as usize] > 1 || succ[f].contains(&(f as u32));
        if !in_cycle {
            continue;
        }
        let id = FuncId::from_u32(f as u32);
        *by_source.entry(format!("{:?}", program.function(id).source())).or_insert(0) += 1;
        let callers = program.callers(id);
        if callers.iter().any(|e| !e.is_tail()) {
            called += 1;
        }
        let mut jumpers: Vec<_> = callers.iter().filter(|e| e.is_tail()).map(|e| e.function()).collect();
        jumpers.dedup();
        if jumpers.len() == 1 && callers.iter().all(|e| e.is_tail()) {
            one_jumper += 1;
        }
    }
    println!(
        "tail-cycle members by source: {by_source:?}; {called} also called, {one_jumper} with one jumper and no call"
    );
    println!(
        "{path}: {n} functions; {cyc_components} cyclic components with {cyc_functions} functions (largest {largest}); \
         edges inside components: {calls} calls, {tails} tail calls; tail cycles: {tail_cycles} (largest {largest_tail}) and {self_tail} self tail calls, \
         {in_tail_cycle} functions, {cycle_edges} tail edges inside them"
    );
}

/// Iterative Tarjan: the component number of every node.
fn tarjan(succ: &[Vec<u32>]) -> Vec<u32> {
    let n = succ.len();
    const UNVISITED: u32 = u32::MAX;
    let mut index = vec![UNVISITED; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut scc = vec![0u32; n];
    let mut stack = Vec::new();
    let mut frames: Vec<(u32, usize)> = Vec::new();
    let (mut next, mut next_scc) = (0u32, 0u32);
    for root in 0..n {
        if index[root] != UNVISITED {
            continue;
        }
        frames.push((root as u32, 0));
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root as u32);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut pos)) = frames.last_mut() {
            if let Some(&w) = succ[v as usize].get(*pos) {
                *pos += 1;
                let w = w as usize;
                if index[w] == UNVISITED {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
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
            if let Some(&(p, _)) = frames.last() {
                low[p as usize] = low[p as usize].min(low[v]);
            }
            if low[v] == index[v] {
                while let Some(w) = stack.pop() {
                    on_stack[w as usize] = false;
                    scc[w as usize] = next_scc;
                    if w as usize == v {
                        break;
                    }
                }
                next_scc += 1;
            }
        }
    }
    scc
}
