//! Merging duplicated tests: the inverse of the compiler's tail duplication of a test.
//!
//! `x = f(); if (x != 0) A; else B;` copied into both arms of an `if` before it gives two blocks
//! that end with the same computation and the same branch to `A` and `B`, from different inputs.
//! The common end is moved into one new block whose parameters are those inputs; the blocks jump
//! there. `docs/internals/OPT.md` section 5 states the conditions.

use fd_core::BitSet;
use fd_ir::{Block, Edge, Function, Inst, InstData, Op, Sub, Ty};

use crate::undo::UndoLog;

/// Longest common end looked for, in instructions besides the branch.
const MAX_SUFFIX: usize = 16;

/// Reusable state of [`merge_tests`].
#[derive(Default)]
pub(crate) struct MergeScratch {
    /// Values used outside their block (an operand or an argument of another block's edge).
    pub(crate) escapes: BitSet<Inst>,
    /// Branching blocks by the pair of blocks they branch to.
    keys: Vec<(Block, Block, Block)>,
    /// Candidates of the class being built and the length of their common end with the
    /// representative.
    members: Vec<(Block, usize)>,
    member_blocks: Vec<Block>,
    /// Pairs of instructions of the representative and of one member, from the end.
    pairs: Vec<(Inst, Inst)>,
    /// The operand places of the representative's end outside it, and per place the value of
    /// the representative and of every member (`columns` values per place).
    places: Vec<Place>,
    values: Vec<Inst>,
    /// Per place: the parameter of the new block that replaces it, or `Inst::NONE`.
    slot_of: Vec<u32>,
    taken: BitSet<Block>,
    /// Edges into each block.
    in_edges: Vec<u32>,
    args: Vec<Inst>,
    params: Vec<Inst>,
    slot_rows: Vec<usize>,
    moved: Vec<Inst>,
}

/// An operand of the representative's end: an instruction operand or a block argument of its
/// branch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    Operand(Inst, u32),
    /// Edge 0 or 1 of the branch (in the representative's order), argument index.
    Arg(u32, u32),
}

/// Moves the common end of branching blocks that test the same way into one new block. Returns
/// the number of blocks that now jump to such a block.
pub(crate) fn merge_tests(
    func: &mut Function,
    s: &mut MergeScratch,
    log: &mut UndoLog,
    focus: Option<&BitSet<Block>>,
    escapes_current: bool,
) -> u32 {
    if !escapes_current {
        compute_escapes(func, &mut s.escapes);
    }
    s.in_edges.clear();
    s.in_edges.resize(func.num_blocks(), 0);
    for block in func.blocks() {
        if let Some(term) = func.terminator(block) {
            for edge in func.succ_edges(term) {
                s.in_edges[func.edge_target(edge).index()] += 1;
            }
        }
    }
    s.keys.clear();
    for block in func.blocks() {
        let Some((_, a, b)) = branch_edges(func, block) else { continue };
        let (a, b) = (func.edge_target(a), func.edge_target(b));
        if a == b || a == block || b == block {
            continue;
        }
        if focus.is_some_and(|focus| !focus.contains(a) && !focus.contains(b)) {
            continue;
        }
        s.keys.push((a.min(b), a.max(b), block));
    }
    s.keys.sort_unstable();
    s.taken.reset(func.num_blocks());
    let mut merged = 0;
    let mut start = 0;
    while start < s.keys.len() {
        let mut end = start + 1;
        while end < s.keys.len() && (s.keys[end].0, s.keys[end].1) == (s.keys[start].0, s.keys[start].1) {
            end += 1;
        }
        for first in start..end {
            let representative = s.keys[first].2;
            if !s.taken.contains(representative) {
                merged += merge_class(func, s, log, representative, first + 1..end);
            }
        }
        start = end;
    }
    merged
}

/// Marks every value used by an instruction or an edge of another block than its own.
pub(crate) fn compute_escapes(func: &Function, escapes: &mut BitSet<Inst>) {
    escapes.reset(func.num_insts());
    for block in func.blocks() {
        for inst in func.block_insts(block) {
            for &arg in func.args(inst) {
                if func.inst_block(arg) != Some(block) {
                    escapes.insert(arg);
                }
            }
            for edge in func.succ_edges(inst) {
                for &arg in func.edge_args(edge) {
                    if func.inst_block(arg) != Some(block) {
                        escapes.insert(arg);
                    }
                }
            }
        }
    }
}

/// The branch of `block` and its two edges.
fn branch_edges(func: &Function, block: Block) -> Option<(Inst, Edge, Edge)> {
    let term = func.terminator(block)?;
    if func.op(term) != Op::Branch {
        return None;
    }
    let mut edges = func.succ_edges(term);
    Some((term, edges.next()?, edges.next()?))
}

/// The edges of `member`'s branch in the order of `representative`'s targets.
fn aligned_edges(func: &Function, representative: Block, member: Block) -> Option<[(Edge, Edge); 2]> {
    let (_, r0, r1) = branch_edges(func, representative)?;
    let (_, m0, m1) = branch_edges(func, member)?;
    let (m0, m1) = if func.edge_target(r0) == func.edge_target(m0) { (m0, m1) } else { (m1, m0) };
    Some([(r0, m0), (r1, m1)])
}

/// Builds the class of `representative` from the candidates `others` (indices into `keys`) and
/// merges it; returns the number of blocks merged.
fn merge_class(
    func: &mut Function,
    s: &mut MergeScratch,
    log: &mut UndoLog,
    representative: Block,
    others: core::ops::Range<usize>,
) -> u32 {
    s.members.clear();
    let mut length = MAX_SUFFIX;
    for index in others {
        let block = s.keys[index].2;
        if s.taken.contains(block) {
            continue;
        }
        if let Some(len) = match_length(func, s, representative, block) {
            s.members.push((block, len));
            length = length.min(len);
        }
    }
    if s.members.is_empty() {
        return 0;
    }
    // The common length must still hold every member's condition (`match_length` returned the
    // longest consistent end; a shorter one that holds the condition is consistent too, except
    // that it may cut the condition off).
    let mut kept = 0;
    for i in 0..s.members.len() {
        let block = s.members[i].0;
        if match_at(func, s, representative, block, length) {
            s.members[kept] = (block, length);
            kept += 1;
        }
    }
    s.members.truncate(kept);
    if kept == 0 {
        return 0;
    }
    // Only when one of the two targets is then entered from the new block alone: it becomes an
    // arm of the merged test instead of a join.
    let Some((_, e0, e1)) = branch_edges(func, representative) else { return 0 };
    let class = kept as u32 + 1;
    let single = |edge: Edge| s.in_edges[func.edge_target(edge).index()] == class;
    if !single(e0) && !single(e1) {
        return 0;
    }
    let mut members = core::mem::take(&mut s.member_blocks);
    members.clear();
    members.extend(s.members.iter().map(|&(block, _)| block));
    let merged = collect_places(func, s, representative, &members, length);
    if merged {
        rewrite(func, s, log, representative, &members, length);
        s.taken.insert(representative);
        for &member in &members {
            s.taken.insert(member);
        }
    }
    s.member_blocks = members;
    if merged { kept as u32 + 1 } else { 0 }
}

/// Whether `inst` may move to the start of a new block that its own block jumps to right after
/// it: it reads nothing but its operands (or memory, which nothing between changes) and does
/// not trap.
fn movable(func: &Function, inst: Inst) -> bool {
    let op = func.op(inst);
    if matches!(op, Op::Param | Op::EntryReg | Op::Undef | Op::Shuffle) || op.is_terminator() {
        return false;
    }
    if matches!(op, Op::CallDef | Op::EffectDef | Op::Result) {
        return false; // a projection stays next to its instruction
    }
    op == Op::Load || func.is_removable_when_unused(inst)
}

/// Whether `a` and `b` compute the same operation (operands aside). `inverse`: `b` is the
/// comparison with the inverse predicate.
fn same_shape(func: &Function, a: Inst, b: Inst, inverse: bool) -> bool {
    let (da, db) = (func.inst(a), func.inst(b));
    if da.op != db.op || da.ty != db.ty || func.args(a).len() != func.args(b).len() {
        return false;
    }
    if inverse {
        return da.lane() == db.lane()
            && match da.op {
                Op::ICmp => da.int_cc().inverse() == db.int_cc(),
                Op::FCmp => da.float_cc().inverse() == db.float_cc(),
                _ => false,
            };
    }
    if da.sub != db.sub {
        return false;
    }
    match da.op {
        Op::Const => da.imm() == db.imm(),
        Op::ConstWide => func.const_value(a) == func.const_value(b),
        // The third word is an operand of three-operand ops and the aux word otherwise.
        _ => func.args(a).len() > 2 || da.aux() == db.aux(),
    }
}

/// Pairs the ends of the two blocks instruction by instruction from the branch up, as far as they
/// have the same shape (into `s.pairs`); returns the longest consistent length that contains the
/// branch condition.
fn match_length(
    func: &Function,
    s: &mut MergeScratch,
    representative: Block,
    member: Block,
) -> Option<usize> {
    let (rt, r0, _) = branch_edges(func, representative)?;
    let (mt, m0, _) = branch_edges(func, member)?;
    let swapped = func.edge_target(r0) != func.edge_target(m0);
    let (rcond, mcond) = (func.args(rt)[0], func.args(mt)[0]);
    s.pairs.clear();
    let (mut r, mut m) = (func.prev_inst(rt), func.prev_inst(mt));
    while let (Some(a), Some(b)) = (r, m) {
        if s.pairs.len() == MAX_SUFFIX
            || !movable(func, a)
            || !movable(func, b)
            || s.escapes.contains(a)
            || s.escapes.contains(b)
        {
            break;
        }
        // With the targets swapped the conditions must be inverse comparisons.
        let inverse = swapped && a == rcond;
        if inverse != (swapped && b == mcond) || !same_shape(func, a, b, inverse) {
            break;
        }
        s.pairs.push((a, b));
        r = func.prev_inst(a);
        m = func.prev_inst(b);
    }
    let condition = s.pairs.iter().position(|&(a, b)| a == rcond && b == mcond)?;
    (condition + 1..=s.pairs.len()).rev().find(|&len| consistent(func, s, representative, member, len))
}

/// `match_length` at exactly `len`.
fn match_at(func: &Function, s: &mut MergeScratch, representative: Block, member: Block, len: usize) -> bool {
    match_length(func, s, representative, member).is_some_and(|max| max >= len)
        && consistent(func, s, representative, member, len)
        && {
            let (Some((rt, _, _)), Some((mt, _, _))) =
                (branch_edges(func, representative), branch_edges(func, member))
            else {
                return false;
            };
            let (rcond, mcond) = (func.args(rt)[0], func.args(mt)[0]);
            s.pairs[..len].contains(&(rcond, mcond))
        }
}

fn paired(s: &MergeScratch, len: usize, value: Inst) -> Option<Inst> {
    s.pairs[..len].iter().find(|&&(a, _)| a == value).map(|&(_, b)| b)
}

/// Whether an operand pair is compatible: values defined at the same place in both ends, or two
/// values from outside the ends of one type (the same one, or an input).
fn operand_ok(func: &Function, s: &MergeScratch, len: usize, x: Inst, y: Inst) -> bool {
    match paired(s, len, x) {
        Some(partner) => partner == y,
        None => !s.pairs[..len].iter().any(|&(_, b)| b == y) && func.ty(x) == func.ty(y),
    }
}

/// Whether the ends of length `len` (`s.pairs[..len]`) agree on operands and edge arguments.
fn consistent(func: &Function, s: &MergeScratch, representative: Block, member: Block, len: usize) -> bool {
    for &(a, b) in &s.pairs[..len] {
        let ok = func.args(a).iter().zip(func.args(b)).all(|(&x, &y)| operand_ok(func, s, len, x, y));
        if !ok {
            return false;
        }
    }
    let Some(edges) = aligned_edges(func, representative, member) else { return false };
    edges.iter().all(|&(re, me)| {
        let (xa, xb) = (func.edge_args(re), func.edge_args(me));
        xa.len() == xb.len() && xa.iter().zip(xb).all(|(&x, &y)| operand_ok(func, s, len, x, y))
    })
}

/// The operand places of the representative's end that read a value from outside it, with the
/// value each block reads there; then one parameter per distinct column of values that differ.
fn collect_places(
    func: &mut Function,
    s: &mut MergeScratch,
    representative: Block,
    members: &[Block],
    len: usize,
) -> bool {
    s.places.clear();
    s.values.clear();
    let columns = members.len() + 1;
    for (column, &member) in members.iter().enumerate() {
        // Re-pair with this member (the first `len` pairs are its common end).
        let matched = match_at(func, s, representative, member, len);
        debug_assert!(matched);
        let mut place_index = 0;
        let mut visit = |s: &mut MergeScratch, place: Place, x: Inst, y: Inst| {
            if column == 0 {
                s.places.push(place);
                s.values.resize(s.values.len() + columns, Inst::NONE);
                let row = s.places.len() - 1;
                s.values[row * columns] = x;
            }
            s.values[place_index * columns + column + 1] = y;
            place_index += 1;
        };
        for i in (0..len).rev() {
            let (a, b) = s.pairs[i];
            for position in 0..func.args(a).len() {
                let (x, y) = (func.args(a)[position], func.args(b)[position]);
                if paired(s, len, x).is_none() {
                    visit(s, Place::Operand(a, position as u32), x, y);
                }
            }
        }
        let Some(edges) = aligned_edges(func, representative, member) else { return false };
        for (which, &(re, me)) in edges.iter().enumerate() {
            for position in 0..func.edge_args(re).len() {
                let (x, y) = (func.edge_args(re)[position], func.edge_args(me)[position]);
                if paired(s, len, x).is_none() {
                    visit(s, Place::Arg(which as u32, position as u32), x, y);
                }
            }
        }
    }
    // A place where every block reads the same value keeps it (its definition dominates every
    // block of the class, hence the new one); one where they read equal constants reads a copy
    // of the constant made in the new block; different constants are not merged (the new block
    // would test a parameter that only says which path came in). The others get a parameter
    // per distinct column.
    let rows = s.places.len();
    s.slot_of.clear();
    s.slot_of.resize(rows, u32::MAX);
    let mut slots = 0u32;
    for row in 0..rows {
        let column = &s.values[row * columns..(row + 1) * columns];
        if column.iter().all(|&value| value == column[0]) {
            continue;
        }
        let constant =
            |value: Inst| (func.op(value) == Op::Const).then(|| (func.ty(value), func.inst(value).imm()));
        if let Some(first) = constant(column[0])
            && column.iter().all(|&value| constant(value).is_some())
        {
            if column.iter().any(|&value| constant(value) != Some(first)) {
                return false;
            }
            s.slot_of[row] = CONSTANT;
            continue;
        }
        let same = (0..row).find(|&earlier| {
            s.slot_of[earlier] != u32::MAX && s.values[earlier * columns..(earlier + 1) * columns] == *column
        });
        s.slot_of[row] = match same {
            Some(earlier) => s.slot_of[earlier],
            None => {
                slots += 1;
                slots - 1
            }
        };
    }
    true
}

/// `slot_of` for a place that reads equal constants.
const CONSTANT: u32 = u32::MAX - 1;

/// Moves the representative's end into a new block with one parameter per input slot; every
/// member drops its end; all jump to the new block.
fn rewrite(
    func: &mut Function,
    s: &mut MergeScratch,
    log: &mut UndoLog,
    representative: Block,
    members: &[Block],
    len: usize,
) {
    let columns = members.len() + 1;
    let join = func.add_block();
    log.block(join);
    // Parameters in slot order, with the type of the values they replace.
    s.params.clear();
    let mut last = None;
    for row in 0..s.places.len() {
        let slot = s.slot_of[row];
        if slot >= CONSTANT || (slot as usize) < s.params.len() {
            continue;
        }
        let param = func.add_param_after(join, func.ty(s.values[row * columns]), last);
        log.param(param);
        last = Some(param);
        s.params.push(param);
    }
    // The arguments each block passes, one per slot: the values of the slot's first row.
    s.slot_rows.clear();
    for slot in 0..s.params.len() {
        let row = (0..s.places.len()).find(|&row| s.slot_of[row] == slot as u32).unwrap_or(0);
        s.slot_rows.push(row);
    }
    let Some((term, r0, r1)) = branch_edges(func, representative) else { return };
    let rep_edges = [r0, r1];
    log.edge(func, r0);
    log.edge(func, r1);
    let va = func.inst_va(term);
    for row in 0..s.places.len() {
        let param = match s.slot_of[row] {
            CONSTANT => {
                let value = s.values[row * columns];
                let constant = func.create_inst(*func.inst(value), va);
                func.append(join, constant);
                log.created(constant);
                constant
            }
            slot => match s.params.get(slot as usize) {
                Some(&param) => param,
                None => continue,
            },
        };
        match s.places[row] {
            Place::Operand(inst, position) => {
                log.operand(func, inst, position as usize);
                func.args_mut(inst)[position as usize] = param;
            }
            Place::Arg(which, position) => {
                func.edge_args_mut(rep_edges[which as usize])[position as usize] = param
            }
        }
    }
    // The representative's end moves, in order.
    s.moved.clear();
    let mut cursor = Some(term);
    for _ in 0..=len {
        let Some(inst) = cursor else { break };
        s.moved.push(inst);
        log.moved(inst, representative);
        cursor = func.prev_inst(inst);
    }
    for i in (0..s.moved.len()).rev() {
        let inst = s.moved[i];
        func.detach(inst);
        func.append(join, inst);
    }
    jump_to(func, s, log, representative, join, columns, 0, va);
    for (index, &member) in members.iter().enumerate() {
        let Some(member_term) = func.terminator(member) else { continue };
        let va = func.inst_va(member_term);
        // The member's end: its branch and the instructions paired with the representative's.
        for _ in 0..=len {
            let Some(inst) = func.last_inst(member) else { break };
            func.detach(inst);
            log.moved(inst, member);
        }
        jump_to(func, s, log, member, join, columns, index + 1, va);
    }
}

#[allow(clippy::too_many_arguments)]
fn jump_to(
    func: &mut Function,
    s: &mut MergeScratch,
    log: &mut UndoLog,
    block: Block,
    join: Block,
    columns: usize,
    column: usize,
    va: fd_ir::Va,
) {
    s.args.clear();
    for &row in &s.slot_rows {
        s.args.push(s.values[row * columns + column]);
    }
    let edge = func.new_edge(join, 0, &s.args);
    let jump = func.create_inst(InstData::nullary(Op::Jump, Sub::NONE, Ty::VOID, edge.as_u32()), va);
    func.append(block, jump);
    log.created(jump);
}
