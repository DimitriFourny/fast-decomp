//! Return demand (INTERFACE.md section 5): what the callers of each function do with its result,
//! once every function has been analysed. A function's result decision can then change: a
//! `likely` value nobody reads becomes `void`, one a caller computes with becomes proven.

use fd_analysis::interface::{ParamShape, ResultDemand, ResultDemands, ResultKind, Summary};
use fd_analysis::types::{CallKinds, KindDemand};
use fd_core::Va;
use fd_discover::{FuncId, Program};
use fd_image::Image;

use crate::worker::Use;

/// What the first pass recorded about one function.
#[derive(Clone, Debug, Default)]
pub(crate) struct DemandRecord {
    /// Per direct call or tail call: the callee and the use of its integer and vector result
    /// registers.
    pub(crate) uses: Box<[(FuncId, [Use; 2])]>,
    /// Per direct call or tail call of a callee whose parameter list is "at least these": the
    /// callee, the argument slots beyond its list the call sets for it, and those it holds a
    /// constant in that may be older than the call (passed-on parameters).
    pub(crate) extra: Box<[(FuncId, [u16; 2])]>,
    /// Per direct call of a member of the function's own call-graph component (lifted without
    /// its summary): the callee and what `FuncOutput::guesses` says of the call (the guessed
    /// list's register slots, the slots holding the function's own entry value, those the call
    /// sets, the stack arguments, whether the text presented the callee's parameters).
    pub(crate) guesses: Box<[CallGuess]>,
    /// Functions whose address the function uses as a value.
    pub(crate) taken: Box<[FuncId]>,
    /// The function's result is a `likely` value (not a prototype's) in the integer (0) or
    /// vector (1) result register, or `void` with a weak candidate in the integer register
    /// ([`WEAK_CANDIDATE`]): return demand can change it.
    pub(crate) sensitive: Option<u8>,
    /// Per direct call of a callee with a summary that shows something: what the function passes
    /// and how it uses the result (kind demand, TYPES.md section 3a).
    pub(crate) kinds: Box<[CallKind]>,
}

/// [`crate::worker::Guess`] with the callee by id.
pub(crate) type CallGuess = (FuncId, u16, u16, u16, u8, bool);

/// [`CallKinds`] in the record's compact form: callee, pointer and other argument slots, result
/// use (1 pointer, 2 other, 0 none).
#[derive(Clone, Copy, Debug)]
pub(crate) struct CallKind(FuncId, u16, u16, u8);

/// `DemandRecord::sensitive`: the text prints `void` and leaves out a weak candidate
/// (`FuncResult::candidate`), which a caller's use of the register makes the result.
pub(crate) const WEAK_CANDIDATE: u8 = 2;
/// `DemandRecord::sensitive`: the printed value is `void` when no caller reads the register
/// (`FuncResult::unused_voids`).
pub(crate) const UNUSED_VOIDS: u8 = 3;

impl DemandRecord {
    pub(crate) fn new(
        program: &Program,
        calls: &[(Va, [Use; 2], [u16; 2])],
        guesses: &[crate::worker::Guess],
        addresses: &[u64],
        sensitive: Option<u8>,
        kinds: &[CallKinds],
    ) -> Self {
        let extra = calls
            .iter()
            .filter(|c| c.2 != [0, 0])
            .filter_map(|&(t, _, e)| program.function_at(t).map(|f| (f, e)))
            .collect();
        let uses = calls.iter().filter_map(|&(t, u, _)| program.function_at(t).map(|f| (f, u))).collect();
        let guesses = guesses
            .iter()
            .filter_map(|&(t, guessed, forwarded, set, stack, presented)| {
                program.function_at(t).map(|f| (f, guessed, forwarded, set, stack, presented))
            })
            .collect();
        let taken = addresses.iter().filter_map(|&a| program.function_at(Va(a))).collect();
        let kinds = kinds
            .iter()
            .filter(|k| k.ptr_args | k.other_args != 0 || k.result.is_some())
            .filter_map(|k| {
                let result = match k.result {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                program.function_at(k.target).map(|f| CallKind(f, k.ptr_args, k.other_args, result))
            })
            .collect();
        DemandRecord { uses, extra, guesses, taken, sensitive, kinds }
    }
}

/// Kind demand (TYPES.md section 3a): per function, the result is a pointer when some caller
/// uses it as one (proven in the caller) and none as an integer or a float; a parameter slot
/// likewise from what the callers pass. Callers outside the image are not seen, so this is
/// presentation evidence only (`likely`).
pub(crate) fn kinds(n: usize, records: &[Option<&DemandRecord>]) -> Vec<KindDemand> {
    // Per function: result (pointer votes, other votes), slots (pointer, other) masks.
    let mut result = vec![(0u32, 0u32); n];
    let mut ptr = vec![0u16; n];
    let mut other = vec![0u16; n];
    for record in records.iter().flatten() {
        for &CallKind(callee, ptr_args, other_args, use_) in record.kinds.iter() {
            let f = callee.index();
            if f >= n {
                continue;
            }
            match use_ {
                1 => result[f].0 += 1,
                2 => result[f].1 += 1,
                _ => {}
            }
            ptr[f] |= ptr_args;
            other[f] |= other_args;
        }
    }
    (0..n)
        .map(|f| KindDemand {
            result_ptr: result[f].0 > 0 && result[f].1 == 0,
            param_ptr: ptr[f] & !other[f],
        })
        .collect()
}

/// Per function, whether every caller is known and there is one: the function is not
/// exported, not an entry point, not the target of a relocated pointer, its address is used as a
/// value by no function, every function calling it was processed, and it has a direct caller.
/// Also per function and result register (integer, vector) the strongest use a caller makes of
/// it beyond forwarding it, and the forwarding edges (callee, caller, register).
#[allow(clippy::type_complexity)]
fn callers(
    program: &Program,
    image: &Image,
    records: &[Option<&DemandRecord>],
) -> (Vec<bool>, [Vec<Use>; 2], Vec<(FuncId, FuncId, usize)>) {
    let n = program.num_functions();
    let mut open = vec![false; n];
    let mark = |va: u64, open: &mut Vec<bool>| {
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
    let mut forwards: Vec<(FuncId, FuncId, usize)> = Vec::new();
    let mut level = [vec![Use::None; n], vec![Use::None; n]];
    let mut has_callers = vec![false; n];
    for (caller, record) in records.iter().enumerate() {
        let Some(record) = record else { continue };
        for &f in record.taken.iter() {
            open[f.index()] = true;
        }
        for &(callee, uses) in record.uses.iter() {
            has_callers[callee.index()] = true;
            for (class, &use_) in uses.iter().enumerate() {
                if use_ == Use::Forwarded {
                    forwards.push((callee, FuncId::from_u32(caller as u32), class));
                } else if use_ > Use::Forwarded {
                    level[class][callee.index()] = level[class][callee.index()].max(use_);
                }
            }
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
    let complete = (0..n).map(|f| !open[f] && has_callers[f]).collect();
    (complete, level, forwards)
}

/// The demand of every function (by id) from the records of all of them (`None`: the function
/// was not processed), and per function whether its callers are all known. Callers are complete
/// only for a function that is not exported, not an entry point, not the target of a relocated
/// pointer and whose address no function uses as a value, and that has at least one direct
/// caller. A result register is `Unused` only when no caller can read it: any use as an
/// argument (proven or `likely`, or a snapshot entry a callee may read), a store, a comparison
/// counts, and a caller that returns it unchanged counts as its own callers' use.
///
/// `prints` (where the compiler keeps unread results, INTERFACE.md section 5): the function
/// prints its integer result whatever its callers do. A callee's result that reaches such a
/// function's result is shown by its text (`return f(x) * 5;`, `return f(x);`), so it counts as
/// read: the callee, were it a weak candidate, prints its value.
pub(crate) fn compute(
    program: &Program,
    image: &Image,
    records: &[Option<&DemandRecord>],
    prints: &dyn Fn(usize) -> bool,
) -> (Vec<ResultDemands>, Vec<bool>) {
    let n = program.num_functions();
    // Both fixpoints below are of monotone systems: the order of the edges changes only how many
    // passes they take, not the result.
    let (complete, mut levels, edges) = callers(program, image, records);
    let mut per_class: [Vec<ResultDemand>; 2] = [Vec::new(), Vec::new()];
    for (class, level) in levels.iter_mut().enumerate() {
        if class == 0 {
            for &(callee, caller, c) in &edges {
                if c == 0 && prints(caller.index()) && level[callee.index()] < Use::Likely {
                    level[callee.index()] = Use::Likely;
                }
            }
        }
        // Uses, to a fixpoint: a forwarding caller passes its own demand on.
        loop {
            let mut changed = false;
            for &(callee, caller, c) in &edges {
                if c == class && level[caller.index()] > level[callee.index()] {
                    level[callee.index()] = level[caller.index()];
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // Unused: no use, complete callers, and every forwarding caller unused (greatest
        // fixpoint).
        let mut unused: Vec<bool> = (0..n).map(|f| level[f] == Use::None && complete[f]).collect();
        loop {
            let mut changed = false;
            for &(callee, caller, c) in &edges {
                if c == class && unused[callee.index()] && !unused[caller.index()] {
                    unused[callee.index()] = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        per_class[class] = (0..n)
            .map(|f| match level[f] {
                Use::Semantic => ResultDemand::UsedProven,
                Use::Likely => ResultDemand::Used,
                _ if unused[f] => ResultDemand::Unused,
                _ => ResultDemand::Unknown,
            })
            .collect();
    }
    let demands = (0..n).map(|f| ResultDemands { int: per_class[0][f], vec: per_class[1][f] }).collect();
    (demands, complete)
}

/// Passed-on parameters (INTERFACE.md section 3): per function, the argument slots its summary
/// reads beyond its parameter list that every direct call or tail call of it sets for it (a
/// constant, or a value defined only for that call), taken in the ABI's order from the first
/// slot after its parameters, without a gap. `likely` parameters: the callers' setting them is
/// the evidence. A function with no direct caller gets none.
pub(crate) fn passed_on_params(
    abi: &fd_ir::AbiDesc,
    summaries: &[std::sync::OnceLock<Summary>],
    records: &[Option<&DemandRecord>],
) -> Vec<u16> {
    let n = summaries.len();
    // Per function: direct call sites, and per slot the sites that set it and those that only
    // hold a constant in it.
    let mut sites = vec![0u32; n];
    let mut set: Vec<[[u32; 2]; 16]> = vec![[[0; 2]; 16]; n];
    for record in records.iter().flatten() {
        for &(callee, _) in record.uses.iter() {
            if let Some(c) = sites.get_mut(callee.index()) {
                *c += 1;
            }
        }
        for &(callee, [slots, constants]) in record.extra.iter() {
            let Some(counts) = set.get_mut(callee.index()) else { continue };
            for (k, count) in counts.iter_mut().enumerate() {
                if slots & (1 << k) != 0 {
                    count[0] += 1;
                } else if constants & (1 << k) != 0 {
                    count[1] += 1;
                }
            }
        }
    }
    let ints = abi.int_args.len().min(16);
    (0..n)
        .map(|f| {
            let Some(summary) = summaries[f].get() else { return 0 };
            let shape = summary.params;
            if shape.extra == 0 || shape.variadic || sites[f] < 2 {
                return 0;
            }
            // Every site sets the slot or holds a constant in it, and one at least sets it. A
            // constant counts as set only after a call that changes the register
            // (`set_again`: the IR places a shared constant at its first use, so the caller's
            // own `xor ecx, ecx` before its first call looks like a constant `rep stos` left).
            let all = |k: usize| set[f][k][0] >= 1 && set[f][k][0] + set[f][k][1] == sites[f];
            let mut out = 0u16;
            // The integer slots after the last parameter (Win64: the positions), in order.
            let present = |k: usize| {
                shape.present & (1 << k) != 0
                    || (abi.args_share_positions && ints + k < 16 && shape.present & (1 << (ints + k)) != 0)
            };
            let start = (0..ints).rev().find(|&k| present(k)).map_or(0, |k| k + 1);
            for k in start..ints {
                if shape.extra & (1 << k) == 0 || !all(k) {
                    break;
                }
                out |= 1 << k;
            }
            out
        })
        .collect()
}

/// Passed-on parameters through calls inside a call-graph component (INTERFACE.md section 3): a
/// function that hands its own entry value of an integer argument register, unchanged, to a member
/// of its component that reads that slot as a proven parameter, takes it as a `likely`
/// parameter. The analysis could not see it (the callee's summary was computed beside the
/// function's: premise P1 made the call read every argument register, and the entry value was only
/// a guessed argument). Added to `extra` (per function, the slots `passed_on_params` gave). A
/// callee's `likely` parameters are no evidence: following them made `vdbeMemAddTerminator` of
/// `sqlite-clang-O2` take `sqlite3VdbeMemGrow`'s guessed fourth one, and vector registers left
/// untouched take any vector parameter.
pub(crate) fn forwarded_params(
    abi: &fd_ir::AbiDesc,
    schedule: &crate::schedule::Schedule,
    summaries: &[std::sync::OnceLock<Summary>],
    records: &[Option<&DemandRecord>],
    extra: &mut [u16],
) {
    let n = summaries.len().min(records.len()).min(extra.len());
    let ints = abi.int_args.len().min(16);
    let int_slots = ((1u32 << ints) - 1) as u16;
    let known = |f: usize| summaries[f].get().filter(|s| s.known);
    for f in 0..n {
        let (Some(record), Some(summary)) = (records[f], known(f)) else { continue };
        let shape = summary.params;
        let mut open = shape.extra & !extra[f] & int_slots;
        if shape.variadic || open == 0 {
            continue;
        }
        if abi.args_share_positions {
            // Win64: a position the list takes (integer or vector) holds no further one.
            for p in 0..ints.min(16 - ints) {
                if shape.present & (1u16 << p | 1u16 << (ints + p)) != 0 {
                    open &= !(1u16 << p);
                }
            }
        }
        let own = schedule.component_of(FuncId::from_u32(f as u32));
        for &(g, _, forwarded, _, _, _) in record.guesses.iter() {
            if g.index() >= n || own.is_none() || schedule.component_of(g) != own {
                continue;
            }
            let Some(callee) = known(g.index()) else { continue };
            let mut read = 0u16;
            for k in 0..ints {
                if abi.int_args.get(k).is_some_and(|&r| callee.reads.contains(r)) {
                    read |= 1 << k;
                }
            }
            let gain = forwarded & callee.params.present & !callee.params.likely & read & open;
            extra[f] |= gain;
            open &= !gain;
        }
    }
}

/// Per function, whether a call inside its own call-graph component that its first text could
/// not present (the callee's summary was not published yet when the function was analysed) prints
/// otherwise once presented: the second pass processes it again. Where the two lists are the same
/// the texts are the same (`present.rs`, `presented_args`), so the last text of every function
/// presents every such call, whatever order the threads processed the component in.
pub(crate) fn presented_reruns(
    abi: &fd_ir::AbiDesc,
    schedule: &crate::schedule::Schedule,
    summaries: &[std::sync::OnceLock<Summary>],
    records: &[Option<&DemandRecord>],
    extra: &[u16],
) -> Vec<bool> {
    (0..summaries.len())
        .map(|f| {
            let Some(record) = records.get(f).copied().flatten() else { return false };
            let own = schedule.component_of(FuncId::from_u32(f as u32));
            record.guesses.iter().any(|&(g, guessed, _, set, stack, presented)| {
                if presented || own.is_none() || schedule.component_of(g) != own {
                    return false;
                }
                let Some(callee) = summaries.get(g.index()).and_then(|s| s.get()) else { return false };
                if !callee.known || callee.params.variadic {
                    return false;
                }
                let gained = extra.get(g.index()).copied().unwrap_or(0);
                presented_differs(abi, callee, gained, guessed, set, stack)
            })
        })
        .collect()
}

/// Whether a call whose guessed list holds the register slots `guessed` and `stack` stack
/// arguments prints another list with its callee presented (`present.rs`, `presented_args`):
/// the callee's parameters (and those `gained` in the second pass), a position the callee does
/// not read printed only when the call sets it (`set`), and after the list the integer slots the
/// call sets, in order.
fn presented_differs(
    abi: &fd_ir::AbiDesc,
    callee: &Summary,
    gained: u16,
    guessed: u16,
    set: u16,
    stack: u8,
) -> bool {
    let shape = callee.params;
    let present = shape.present | gained;
    if stack != shape.stack_slots {
        return true;
    }
    for k in 0..16 {
        if present & guessed & (1 << k) != 0
            && let Some(reg) = ParamShape::slot_reg(abi, k)
            && !callee.reads.contains(reg)
            && set & (1 << k) == 0
        {
            // No value where the guess may print one.
            return true;
        }
    }
    let mut shown = present;
    if !abi.args_share_positions && shape.stack_slots == 0 {
        let ints = abi.int_args.len().min(16);
        let top = (0..ints).rev().find(|&k| present & (1 << k) != 0).map_or(0, |k| k + 1);
        for k in top..ints {
            if set & (1 << k) == 0 {
                break;
            }
            shown |= 1 << k;
        }
    }
    shown != guessed
}

/// The part of `demand` the function's own evidence left open: the result when its kind is
/// undecided (an integer register's 64-bit value), the parameter slots of undecided kind.
pub(crate) fn new_kinds(abi: &fd_ir::AbiDesc, summary: &Summary, demand: KindDemand) -> KindDemand {
    use fd_analysis::types::Kind;
    let shape = &summary.types;
    let result = summary.result;
    let result_ptr = demand.result_ptr
        && shape.result == Kind::Unknown
        && result.kind == ResultKind::Value
        && result.bits == 64
        && result.reg.is_some_and(|reg| abi.int_results.contains(&reg));
    let mut param_ptr = 0u16;
    for slot in 0..abi.int_args.len().min(16) {
        if demand.param_ptr & (1 << slot) != 0
            && summary.params.present & (1 << slot) != 0
            && shape.kind(slot) == Kind::Unknown
        {
            param_ptr |= 1 << slot;
        }
    }
    KindDemand { result_ptr, param_ptr }
}
