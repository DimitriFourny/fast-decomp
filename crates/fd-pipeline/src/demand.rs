//! Return demand (INTERFACE.md section 5): what the callers of each function do with its result,
//! once every function has been analysed. A function's result decision can then change: a
//! `likely` value nobody reads becomes `void`, one a caller computes with becomes proven.

use fd_analysis::interface::ResultDemand;
use fd_core::Va;
use fd_discover::{FuncId, Program};
use fd_image::Image;

use crate::worker::Use;

/// What the first pass recorded about one function.
#[derive(Clone, Debug, Default)]
pub(crate) struct DemandRecord {
    /// Per direct call or tail call: the callee and the use of its result.
    pub(crate) uses: Box<[(FuncId, Use)]>,
    /// Functions whose address the function uses as a value.
    pub(crate) taken: Box<[FuncId]>,
    pub(crate) sensitive: bool,
}

impl DemandRecord {
    pub(crate) fn new(program: &Program, uses: &[(Va, Use)], addresses: &[u64], sensitive: bool) -> Self {
        let uses = uses.iter().filter_map(|&(t, u)| program.function_at(t).map(|f| (f, u))).collect();
        let taken = addresses.iter().filter_map(|&a| program.function_at(Va(a))).collect();
        DemandRecord { uses, taken, sensitive }
    }
}

/// The demand of every function (by id) from the records of all of them (`None`: the function
/// was not processed). Callers are complete only for a function that is not exported, not an
/// entry point, not the target of a relocated pointer and whose address no function uses as a
/// value, and that has at least one direct caller.
pub(crate) fn compute(
    program: &Program,
    image: &Image,
    records: &[Option<&DemandRecord>],
) -> Vec<ResultDemand> {
    let n = program.num_functions();
    let mut open = vec![false; n];
    let mut mark = |va: u64, open: &mut Vec<bool>| {
        if let Some(f) = program.function_at(Va(va)) {
            open[f.index()] = true;
        }
    };
    for export in image.exports() {
        if let Some(va) = export.va {
            mark(va, &mut open);
        }
    }
    for entry in image.entry_points() {
        mark(entry.va, &mut open);
    }
    for slot in image.pointer_slots() {
        mark(slot.target, &mut open);
    }
    // Per callee: (caller, use).
    let mut edges: Vec<(FuncId, FuncId, Use)> = Vec::new();
    let mut has_callers = vec![false; n];
    for (caller, record) in records.iter().enumerate() {
        let Some(record) = record else { continue };
        for &f in record.taken.iter() {
            open[f.index()] = true;
        }
        for &(callee, use_) in record.uses.iter() {
            has_callers[callee.index()] = true;
            edges.push((callee, FuncId::from_u32(caller as u32), use_));
        }
    }
    // A function some record is missing for (not processed) leaves its callees open.
    for (f, record) in records.iter().enumerate() {
        if record.is_none() {
            for edge in program.callees(FuncId::from_u32(f as u32)) {
                open[edge.function().index()] = true;
            }
        }
    }
    edges.sort_unstable();
    // Uses, to a fixpoint: a forwarding caller passes its own demand on.
    let mut level = vec![Use::None; n];
    for &(callee, _, use_) in &edges {
        if use_ > Use::Forwarded {
            level[callee.index()] = level[callee.index()].max(use_);
        }
    }
    loop {
        let mut changed = false;
        for &(callee, caller, use_) in &edges {
            if use_ == Use::Forwarded && level[caller.index()] > level[callee.index()] {
                level[callee.index()] = level[caller.index()];
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Unused: no use, complete callers, and every forwarding caller unused (greatest fixpoint).
    let mut unused: Vec<bool> = (0..n).map(|f| level[f] == Use::None && !open[f] && has_callers[f]).collect();
    loop {
        let mut changed = false;
        for &(callee, caller, use_) in &edges {
            if use_ == Use::Forwarded && unused[callee.index()] && !unused[caller.index()] {
                unused[callee.index()] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (0..n)
        .map(|f| match level[f] {
            Use::Semantic => ResultDemand::UsedProven,
            Use::Likely => ResultDemand::Used,
            _ if unused[f] => ResultDemand::Unused,
            _ => ResultDemand::Unknown,
        })
        .collect()
}
