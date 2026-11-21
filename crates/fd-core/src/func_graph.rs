//! The decoded function graph: what discovery produces and lifters consume.
//!
//! A [`FuncGraph`] describes one function as basic blocks (address ranges), the edges between them,
//! how each block ends, the recovered jump tables and the call sites. It stores no decoded
//! instructions: a lifter re-decodes the byte ranges.
//!
//! Layout: blocks, edges, call sites, tables and table targets live in five vectors; a block refers
//! to its edges and calls by range. Nothing is allocated per block, and `clear()` keeps every
//! allocation so one graph can be reused for the next function.

use core::fmt;

use crate::{IdxVec, ListRef, Va, define_id};

define_id! {
    /// A basic block of a [`FuncGraph`]. Ids follow address order.
    pub struct FgBlock = "gb";
}

define_id! {
    /// A jump table of a [`FuncGraph`].
    pub struct FgTable = "jt";
}

/// Why control moves along an edge.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum EdgeKind {
    /// The block ends because the next address starts another block.
    Fallthrough,
    /// Unconditional direct jump.
    Jump,
    /// Conditional jump, condition true.
    CondTaken,
    /// Conditional jump, condition false (the next address).
    CondNotTaken,
    /// Entry `i` of the block's jump table.
    SwitchCase(u32),
}

/// A successor edge.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FgEdge {
    pub kind: EdgeKind,
    pub target: FgBlock,
}

/// How a block ends. The successor edges each kind requires are listed on the variants and
/// enforced by [`FuncGraph::validate`]. A call that returns does not end a block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockEnd {
    /// The next address starts another block of this function. One `Fallthrough` edge.
    Fallthrough,
    /// Unconditional direct jump inside the function. One `Jump` edge.
    Jump,
    /// Conditional jump inside the function. A `CondTaken` edge then a `CondNotTaken` edge.
    CondJump,
    /// Conditional jump whose taken target is another function. One `CondNotTaken` edge.
    CondTailCall { target: Va },
    /// Conditional jump inside the function whose other successor, the next address, belongs to
    /// another function: when the jump is not taken, control runs on into the function that
    /// starts at `target` (which is the block's end). One `CondTaken` edge.
    CondFallOut { target: Va },
    /// Indirect jump through a recovered jump table. One `SwitchCase(i)` edge per table entry.
    Switch { table: FgTable },
    /// Return to the caller. No edge.
    Return,
    /// Jump to another function; `target` is known for a direct jump. No edge.
    TailCall { target: Option<Va> },
    /// The next address belongs to another function: control runs on into the function that
    /// starts at `target` (which is the block's end). The block's last instruction is not a
    /// jump. No edge.
    FallOut { target: Va },
    /// Indirect jump whose targets were not proven. No edge; nothing is invented.
    IndirectJump,
    /// A trapping instruction (`ud2`, `int3`, ...). No edge.
    Trap,
    /// The block's last call site does not return. No edge.
    NoReturnCall,
    /// The bytes at `end` do not decode. No edge.
    Invalid,
    /// The block could not be followed further for another reason (unmapped bytes, an instruction
    /// with unknown control flow). No edge.
    Unknown,
}

/// A call instruction inside a block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CallSite {
    /// Address of the call instruction.
    pub va: Va,
    /// The callee, when the call is direct (or was resolved to one).
    pub target: Option<Va>,
    /// The callee was proven not to return. Such a call is the last one of a `NoReturnCall` block.
    pub noreturn: bool,
}

/// How a jump-table entry encodes its target: `base + (extend(entry) << shift)`, modulo 2^64.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EntryEncoding {
    /// Entry size in bytes: 1, 2, 4 or 8.
    pub size: u8,
    /// Entries are sign-extended (otherwise zero-extended) to 64 bits.
    pub signed: bool,
    pub shift: u8,
    /// `Va(0)` for absolute entries.
    pub base: Va,
}

impl EntryEncoding {
    /// Entries are absolute addresses of `size` bytes.
    pub const fn absolute(size: u8) -> Self {
        EntryEncoding { size, signed: false, shift: 0, base: Va(0) }
    }

    /// Entries are signed offsets of `size` bytes from `base`.
    pub const fn relative(size: u8, base: Va) -> Self {
        EntryEncoding { size, signed: true, shift: 0, base }
    }

    /// The target encoded by the raw little-endian entry value `raw` (its low `size` bytes).
    pub fn decode(self, raw: u64) -> Va {
        let bits = u32::from(self.size.clamp(1, 8)) * 8;
        let unused = 64 - bits;
        let value =
            if self.signed { ((raw << unused) as i64 >> unused) as u64 } else { raw << unused >> unused };
        Va(self.base.0.wrapping_add(value.wrapping_shl(u32::from(self.shift))))
    }
}

/// A recovered jump table. Entry `i` is selected when the selector equals `i`. The selector was
/// proven to be below the number of entries, unless `bound_proven` is false.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JumpTable {
    /// Address of entry 0.
    pub table_va: Va,
    pub entry: EntryEncoding,
    /// Address of the instruction that reads the table entry. The selector is the value of that
    /// instruction's index operand at that point.
    pub load_va: Va,
    /// Whether the code proves that the selector is below the number of entries. When it does
    /// not (a table that the code indexes without a check, whose extent discovery took from
    /// where plausible entries end: a heuristic), a selector outside the entries is possible as
    /// far as the graph knows, and where control goes then is unknown.
    pub bound_proven: bool,
    targets: ListRef,
}

/// A basic block: the instructions in `[start, end)`, executed in address order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FgBlockData {
    pub start: Va,
    /// One past the last byte of the block's last instruction (for `Invalid`: the address of the
    /// bytes that do not decode).
    pub end: Va,
    pub end_kind: BlockEnd,
    edges: ListRef,
    calls: ListRef,
}

/// One discovered function. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FuncGraph {
    entry: Va,
    blocks: IdxVec<FgBlock, FgBlockData>,
    edges: Vec<FgEdge>,
    calls: Vec<CallSite>,
    tables: IdxVec<FgTable, JumpTable>,
    table_targets: Vec<Va>,
}

impl FuncGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Empties the graph and keeps its allocations.
    pub fn clear(&mut self) {
        self.entry = Va(0);
        self.blocks.clear();
        self.edges.clear();
        self.calls.clear();
        self.tables.clear();
        self.table_targets.clear();
    }

    /// The function's entry address. It is the start of [`entry_block`](Self::entry_block).
    pub fn entry(&self) -> Va {
        self.entry
    }

    /// The block that starts at the entry address.
    pub fn entry_block(&self) -> Option<FgBlock> {
        self.block_at(self.entry)
    }

    pub fn num_blocks(&self) -> usize {
        self.blocks.len()
    }

    /// Blocks in address order.
    pub fn blocks(&self) -> &IdxVec<FgBlock, FgBlockData> {
        &self.blocks
    }

    pub fn block(&self, block: FgBlock) -> &FgBlockData {
        &self.blocks[block]
    }

    /// Successor edges of `block`, in the order its `BlockEnd` documents.
    pub fn succs(&self, block: FgBlock) -> &[FgEdge] {
        let r = self.blocks[block].edges;
        &self.edges[r.start as usize..][..r.len()]
    }

    /// Call sites inside `block`, by increasing address.
    pub fn calls(&self, block: FgBlock) -> &[CallSite] {
        let r = self.blocks[block].calls;
        &self.calls[r.start as usize..][..r.len()]
    }

    /// Every call site of the function, by block then address.
    pub fn all_calls(&self) -> &[CallSite] {
        &self.calls
    }

    pub fn tables(&self) -> &IdxVec<FgTable, JumpTable> {
        &self.tables
    }

    pub fn table(&self, table: FgTable) -> &JumpTable {
        &self.tables[table]
    }

    /// Targets of `table`, one per selector value. Its length is the proven selector bound.
    pub fn table_targets(&self, table: FgTable) -> &[Va] {
        let r = self.tables[table].targets;
        &self.table_targets[r.start as usize..][..r.len()]
    }

    /// The block starting exactly at `va`.
    pub fn block_at(&self, va: Va) -> Option<FgBlock> {
        let index = self.blocks.as_slice().binary_search_by_key(&va, |b| b.start).ok()?;
        Some(FgBlock::from_u32(index as u32))
    }

    /// The block whose range contains `va`.
    pub fn block_containing(&self, va: Va) -> Option<FgBlock> {
        let after = self.blocks.as_slice().partition_point(|b| b.start <= va);
        let block = FgBlock::from_u32(after.checked_sub(1)? as u32);
        (va < self.blocks[block].end).then_some(block)
    }

    /// Total size in bytes of the function's blocks.
    pub fn code_size(&self) -> u64 {
        self.blocks.iter().map(|b| b.end.0.saturating_sub(b.start.0)).sum()
    }

    /// Checks every structural rule of the graph and returns the first violation.
    pub fn validate(&self) -> Result<(), FuncGraphError> {
        use FuncGraphError as E;
        if self.blocks.is_empty() {
            return Err(E::NoBlocks);
        }
        if self.entry_block().is_none() {
            return Err(E::EntryNotABlock { entry: self.entry });
        }
        for table in self.tables.iter() {
            let ok = matches!(table.entry.size, 1 | 2 | 4 | 8)
                && table.entry.shift < 64
                && !table.targets.is_empty();
            if !ok {
                return Err(E::BadTable { table_va: table.table_va });
            }
        }
        let mut previous_end = Va(0);
        for (id, block) in self.blocks.iter_enumerated() {
            if block.end <= block.start {
                return Err(E::EmptyBlock { block: block.start });
            }
            if block.start < previous_end {
                return Err(E::Overlap { block: block.start });
            }
            previous_end = block.end;
            self.validate_edges(id, block)?;
            self.validate_calls(id, block)?;
        }
        Ok(())
    }

    /// Panics in debug builds when [`validate`](Self::validate) fails. For discovery's own checks.
    pub fn debug_validate(&self) {
        if cfg!(debug_assertions)
            && let Err(error) = self.validate()
        {
            panic!("invalid FuncGraph for {}: {error}", self.entry);
        }
    }

    fn validate_edges(&self, id: FgBlock, block: &FgBlockData) -> Result<(), FuncGraphError> {
        let bad = Err(FuncGraphError::EdgeMismatch { block: block.start });
        let edges = self.succs(id);
        if edges.iter().any(|e| self.blocks.get(e.target).is_none()) {
            return bad;
        }
        let kinds_are = |kinds: &[EdgeKind]| edges.iter().map(|e| e.kind).eq(kinds.iter().copied());
        let next_is = |edge: &FgEdge| self.blocks[edge.target].start == block.end;
        let ok = match block.end_kind {
            BlockEnd::Fallthrough => kinds_are(&[EdgeKind::Fallthrough]) && next_is(&edges[0]),
            BlockEnd::Jump => kinds_are(&[EdgeKind::Jump]),
            BlockEnd::CondJump => {
                kinds_are(&[EdgeKind::CondTaken, EdgeKind::CondNotTaken]) && next_is(&edges[1])
            }
            BlockEnd::CondTailCall { .. } => kinds_are(&[EdgeKind::CondNotTaken]) && next_is(&edges[0]),
            BlockEnd::CondFallOut { target } => kinds_are(&[EdgeKind::CondTaken]) && target == block.end,
            BlockEnd::FallOut { target } => edges.is_empty() && target == block.end,
            BlockEnd::Switch { table } => {
                let Some(_) = self.tables.get(table) else { return bad };
                let targets = self.table_targets(table);
                edges.len() == targets.len()
                    && edges.iter().zip(targets).enumerate().all(|(i, (edge, &target))| {
                        edge.kind == EdgeKind::SwitchCase(i as u32)
                            && self.blocks[edge.target].start == target
                    })
            }
            BlockEnd::Return
            | BlockEnd::TailCall { .. }
            | BlockEnd::IndirectJump
            | BlockEnd::Trap
            | BlockEnd::NoReturnCall
            | BlockEnd::Invalid
            | BlockEnd::Unknown => edges.is_empty(),
        };
        if ok { Ok(()) } else { bad }
    }

    fn validate_calls(&self, id: FgBlock, block: &FgBlockData) -> Result<(), FuncGraphError> {
        let calls = self.calls(id);
        let mut previous: Option<Va> = None;
        for (i, call) in calls.iter().enumerate() {
            let inside = block.start <= call.va && call.va < block.end;
            if !inside || previous.is_some_and(|p| p >= call.va) {
                return Err(FuncGraphError::CallMisplaced { call: call.va });
            }
            previous = Some(call.va);
            let last = i + 1 == calls.len();
            if call.noreturn && !(last && block.end_kind == BlockEnd::NoReturnCall) {
                return Err(FuncGraphError::NoReturnMismatch { block: block.start });
            }
        }
        if block.end_kind == BlockEnd::NoReturnCall && !calls.last().is_some_and(|c| c.noreturn) {
            return Err(FuncGraphError::NoReturnMismatch { block: block.start });
        }
        Ok(())
    }
}

/// A violated [`FuncGraph`] rule. Addresses identify the offending block, call or table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FuncGraphError {
    NoBlocks,
    /// No block starts at the entry address.
    EntryNotABlock {
        entry: Va,
    },
    /// `end <= start`.
    EmptyBlock {
        block: Va,
    },
    /// The block starts before the previous block ends, or two blocks share a start.
    Overlap {
        block: Va,
    },
    /// An edge of a block under construction names an address where no block starts.
    EdgeTargetNotABlock {
        block: Va,
        target: Va,
    },
    /// The block's edges are not the ones its `BlockEnd` requires.
    EdgeMismatch {
        block: Va,
    },
    /// A call site lies outside its block or the block's call sites are not strictly increasing.
    CallMisplaced {
        call: Va,
    },
    /// A `noreturn` call that does not end a `NoReturnCall` block, or such a block without one.
    NoReturnMismatch {
        block: Va,
    },
    /// A table with an entry size other than 1, 2, 4, 8, a shift of 64 or more, or no target.
    BadTable {
        table_va: Va,
    },
}

impl fmt::Display for FuncGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use FuncGraphError as E;
        match *self {
            E::NoBlocks => write!(f, "the graph has no block"),
            E::EntryNotABlock { entry } => write!(f, "no block starts at the entry {entry}"),
            E::EmptyBlock { block } => write!(f, "block {block} is empty"),
            E::Overlap { block } => write!(f, "block {block} overlaps the block before it"),
            E::EdgeTargetNotABlock { block, target } => {
                write!(f, "block {block} has an edge to {target}, where no block starts")
            }
            E::EdgeMismatch { block } => write!(f, "the edges of block {block} do not match how it ends"),
            E::CallMisplaced { call } => write!(f, "call site {call} is outside its block or out of order"),
            E::NoReturnMismatch { block } => {
                write!(f, "block {block}: a noreturn call must be the last call of a NoReturnCall block")
            }
            E::BadTable { table_va } => {
                write!(f, "jump table {table_va} has an invalid encoding or no target")
            }
        }
    }
}

impl std::error::Error for FuncGraphError {}

/// A block being added to a [`FuncGraphBuilder`]; valid until the builder's next `begin`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PendingBlock(u32);

/// Builds a [`FuncGraph`] from blocks given in any order and edges given by target address.
///
/// `finish` sorts the blocks by address, resolves edge targets to block ids, groups edges and call
/// sites per block and validates the result. The builder's buffers are reused across functions.
#[derive(Default, Debug)]
pub struct FuncGraphBuilder {
    entry: Va,
    blocks: Vec<(Va, Va, BlockEnd)>,
    edges: Vec<(u32, EdgeKind, Va)>,
    calls: Vec<(u32, CallSite)>,
    tables: IdxVec<FgTable, JumpTable>,
    table_targets: Vec<Va>,
    order: Vec<u32>,
    new_id: Vec<u32>,
    cursor: Vec<u32>,
}

impl FuncGraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new function with the given entry address, discarding any unfinished one.
    pub fn begin(&mut self, entry: Va) {
        self.entry = entry;
        self.blocks.clear();
        self.edges.clear();
        self.calls.clear();
        self.tables.clear();
        self.table_targets.clear();
    }

    /// Adds the block `[start, end)`.
    pub fn block(&mut self, start: Va, end: Va, end_kind: BlockEnd) -> PendingBlock {
        self.blocks.push((start, end, end_kind));
        PendingBlock(self.blocks.len() as u32 - 1)
    }

    /// Adds a successor edge to the block starting at `target`. A block's edges keep the order in
    /// which they are added; see [`BlockEnd`] for the order each kind requires.
    pub fn edge(&mut self, from: PendingBlock, kind: EdgeKind, target: Va) {
        self.edges.push((from.0, kind, target));
    }

    /// Adds a call site to `block`. Add a block's call sites by increasing address.
    pub fn call(&mut self, block: PendingBlock, site: CallSite) {
        self.calls.push((block.0, site));
    }

    /// Adds a jump table whose entry `i` jumps to `targets[i]`.
    pub fn jump_table(&mut self, table_va: Va, entry: EntryEncoding, load_va: Va, targets: &[Va]) -> FgTable {
        let start = self.table_targets.len() as u32;
        self.table_targets.extend_from_slice(targets);
        let targets = ListRef { start, len: targets.len() as u32 };
        self.tables.push(JumpTable { table_va, entry, load_va, bound_proven: true, targets })
    }

    /// Records that the selector bound of `table` is not proven (see [`JumpTable::bound_proven`]).
    pub fn bound_not_proven(&mut self, table: FgTable) {
        if let Some(table) = self.tables.get_mut(table) {
            table.bound_proven = false;
        }
    }

    /// Writes the finished graph into `out` (replacing its contents) and validates it.
    /// On error `out` holds an incomplete graph and must not be used.
    pub fn finish(&mut self, out: &mut FuncGraph) -> Result<(), FuncGraphError> {
        out.clear();
        out.entry = self.entry;
        let n = self.blocks.len();
        self.order.clear();
        self.order.extend(0..n as u32);
        self.order.sort_unstable_by_key(|&i| self.blocks[i as usize].0);
        self.new_id.clear();
        self.new_id.resize(n, 0);
        for (new, &old) in self.order.iter().enumerate() {
            self.new_id[old as usize] = new as u32;
            let (start, end, end_kind) = self.blocks[old as usize];
            out.blocks.push(FgBlockData {
                start,
                end,
                end_kind,
                edges: ListRef::EMPTY,
                calls: ListRef::EMPTY,
            });
        }
        // Duplicate starts would make edge resolution ambiguous; report them before resolving.
        if let Some(pair) = out.blocks.as_slice().windows(2).find(|w| w[0].start == w[1].start) {
            return Err(FuncGraphError::Overlap { block: pair[1].start });
        }

        // Group edges per block with a counting sort, which keeps each block's insertion order.
        for &(from, _, _) in &self.edges {
            out.blocks[FgBlock::from_u32(self.new_id[from as usize])].edges.len += 1;
        }
        self.cursor.clear();
        let mut next = 0;
        for block in out.blocks.iter_mut() {
            block.edges.start = next;
            self.cursor.push(next);
            next += block.edges.len;
        }
        out.edges.resize(self.edges.len(), FgEdge { kind: EdgeKind::Jump, target: FgBlock::NONE });
        for &(from, kind, target_va) in &self.edges {
            let from = self.new_id[from as usize] as usize;
            let Some(target) = out.block_at(target_va) else {
                let block = out.blocks.as_slice()[from].start;
                return Err(FuncGraphError::EdgeTargetNotABlock { block, target: target_va });
            };
            out.edges[self.cursor[from] as usize] = FgEdge { kind, target };
            self.cursor[from] += 1;
        }

        for &(block, _) in &self.calls {
            out.blocks[FgBlock::from_u32(self.new_id[block as usize])].calls.len += 1;
        }
        self.cursor.clear();
        let mut next = 0;
        for block in out.blocks.iter_mut() {
            block.calls.start = next;
            self.cursor.push(next);
            next += block.calls.len;
        }
        out.calls.resize(self.calls.len(), CallSite { va: Va(0), target: None, noreturn: false });
        for &(block, site) in &self.calls {
            let block = self.new_id[block as usize] as usize;
            out.calls[self.cursor[block] as usize] = site;
            self.cursor[block] += 1;
        }

        out.tables.clone_from(&self.tables);
        out.table_targets.clone_from(&self.table_targets);
        out.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// entry 0x1000: cond jump to 0x1020 / fall to 0x1008 (which calls and jumps to 0x1020);
    /// 0x1020 returns. A cold block at 0x900 ends in a noreturn call.
    fn diamond(builder: &mut FuncGraphBuilder, graph: &mut FuncGraph) -> Result<(), FuncGraphError> {
        builder.begin(Va(0x1000));
        let ret = builder.block(Va(0x1020), Va(0x1021), BlockEnd::Return);
        let head = builder.block(Va(0x1000), Va(0x1008), BlockEnd::CondJump);
        let mid = builder.block(Va(0x1008), Va(0x1014), BlockEnd::Jump);
        let cold = builder.block(Va(0x900), Va(0x905), BlockEnd::NoReturnCall);
        let _ = ret;
        builder.edge(head, EdgeKind::CondTaken, Va(0x1020));
        builder.edge(mid, EdgeKind::Jump, Va(0x1020));
        builder.edge(head, EdgeKind::CondNotTaken, Va(0x1008));
        builder.call(mid, CallSite { va: Va(0x1008), target: Some(Va(0x2000)), noreturn: false });
        builder.call(cold, CallSite { va: Va(0x900), target: Some(Va(0x3000)), noreturn: true });
        builder.call(mid, CallSite { va: Va(0x100d), target: None, noreturn: false });
        builder.finish(graph)
    }

    #[test]
    fn builder_sorts_and_groups() {
        let mut builder = FuncGraphBuilder::new();
        let mut graph = FuncGraph::new();
        diamond(&mut builder, &mut graph).unwrap();
        graph.debug_validate();
        assert_eq!(graph.num_blocks(), 4);
        let starts: Vec<u64> = graph.blocks().iter().map(|b| b.start.0).collect();
        assert_eq!(starts, [0x900, 0x1000, 0x1008, 0x1020]);
        let head = graph.entry_block().unwrap();
        assert_eq!(head.index(), 1);
        assert_eq!(graph.entry(), Va(0x1000));
        let edges = graph.succs(head);
        assert_eq!(edges[0], FgEdge { kind: EdgeKind::CondTaken, target: FgBlock::from_u32(3) });
        assert_eq!(edges[1], FgEdge { kind: EdgeKind::CondNotTaken, target: FgBlock::from_u32(2) });
        let mid = FgBlock::from_u32(2);
        assert_eq!(graph.calls(mid).iter().map(|c| c.va.0).collect::<Vec<_>>(), [0x1008, 0x100d]);
        assert_eq!(graph.calls(head), []);
        assert_eq!(graph.all_calls().len(), 3);
        assert_eq!(graph.block_at(Va(0x1008)), Some(mid));
        assert_eq!(graph.block_at(Va(0x1009)), None);
        assert_eq!(graph.block_containing(Va(0x1013)), Some(mid));
        assert_eq!(graph.block_containing(Va(0x1014)), None);
        assert_eq!(graph.block_containing(Va(0x10)), None);
        assert_eq!(graph.code_size(), 5 + 8 + 12 + 1);
    }

    #[test]
    fn graph_and_builder_are_reusable() {
        let mut builder = FuncGraphBuilder::new();
        let mut graph = FuncGraph::new();
        diamond(&mut builder, &mut graph).unwrap();
        let first = graph.clone();
        builder.begin(Va(0x10));
        builder.block(Va(0x10), Va(0x11), BlockEnd::Return);
        builder.finish(&mut graph).unwrap();
        assert_eq!(graph.num_blocks(), 1);
        assert!(graph.all_calls().is_empty() && graph.succs(FgBlock::from_u32(0)).is_empty());
        diamond(&mut builder, &mut graph).unwrap();
        assert_eq!(graph, first);
        graph.clear();
        assert_eq!(graph.validate(), Err(FuncGraphError::NoBlocks));
    }

    #[test]
    fn switch_with_table() {
        let mut builder = FuncGraphBuilder::new();
        let mut graph = FuncGraph::new();
        builder.begin(Va(0x100));
        let encoding = EntryEncoding::relative(4, Va(0x5000));
        let table = builder.jump_table(Va(0x5000), encoding, Va(0x104), &[Va(0x120), Va(0x110), Va(0x120)]);
        let head = builder.block(Va(0x100), Va(0x110), BlockEnd::Switch { table });
        builder.block(Va(0x110), Va(0x118), BlockEnd::Fallthrough);
        builder.block(Va(0x120), Va(0x128), BlockEnd::TailCall { target: Some(Va(0x9000)) });
        let stray = builder.block(Va(0x118), Va(0x120), BlockEnd::Fallthrough);
        builder.edge(PendingBlock(1), EdgeKind::Fallthrough, Va(0x118));
        builder.edge(stray, EdgeKind::Fallthrough, Va(0x120));
        for (i, target) in [0x120, 0x110, 0x120].into_iter().enumerate() {
            builder.edge(head, EdgeKind::SwitchCase(i as u32), Va(target));
        }
        builder.finish(&mut graph).unwrap();
        builder.bound_not_proven(table);
        assert!(graph.table(table).bound_proven, "a finished graph is not changed");
        let table = FgTable::from_u32(0);
        assert_eq!(graph.table_targets(table), [Va(0x120), Va(0x110), Va(0x120)]);
        assert_eq!(graph.table(table).load_va, Va(0x104));
        assert!(graph.table(table).bound_proven);
        assert_eq!(graph.tables().len(), 1);
        assert_eq!(graph.succs(graph.entry_block().unwrap()).len(), 3);
        assert_eq!(
            graph.block(FgBlock::from_u32(3)).end_kind,
            BlockEnd::TailCall { target: Some(Va(0x9000)) }
        );
    }

    #[test]
    fn entry_encoding_decodes() {
        assert_eq!(EntryEncoding::absolute(8).decode(0x1234_5678_9abc), Va(0x1234_5678_9abc));
        assert_eq!(EntryEncoding::absolute(4).decode(0xffff_ffff_0040_1000), Va(0x40_1000));
        assert_eq!(EntryEncoding::relative(4, Va(0x5000)).decode(0xffff_fff0), Va(0x4ff0));
        let scaled = EntryEncoding { size: 1, signed: false, shift: 2, base: Va(0x1000) };
        assert_eq!(scaled.decode(0x1ff), Va(0x1000 + 0xff * 4));
    }

    fn single(
        end_kind: BlockEnd,
        setup: impl FnOnce(&mut FuncGraphBuilder, PendingBlock),
    ) -> Result<(), FuncGraphError> {
        let mut builder = FuncGraphBuilder::new();
        builder.begin(Va(0x100));
        let block = builder.block(Va(0x100), Va(0x108), end_kind);
        builder.block(Va(0x108), Va(0x109), BlockEnd::Return);
        builder.block(Va(0x200), Va(0x201), BlockEnd::Return);
        setup(&mut builder, block);
        builder.finish(&mut FuncGraph::new())
    }

    #[test]
    fn validation_rejects_bad_graphs() {
        use FuncGraphError as E;
        let mismatch = Err(E::EdgeMismatch { block: Va(0x100) });
        // Each end kind with its required edges is accepted...
        assert_eq!(single(BlockEnd::Fallthrough, |b, x| b.edge(x, EdgeKind::Fallthrough, Va(0x108))), Ok(()));
        assert_eq!(single(BlockEnd::Jump, |b, x| b.edge(x, EdgeKind::Jump, Va(0x200))), Ok(()));
        let cond_tail = BlockEnd::CondTailCall { target: Va(0x7000) };
        assert_eq!(single(cond_tail, |b, x| b.edge(x, EdgeKind::CondNotTaken, Va(0x108))), Ok(()));
        // Running on into another function: the target is the block's end (0x108).
        let fall_out = BlockEnd::FallOut { target: Va(0x108) };
        assert_eq!(single(fall_out, |_, _| {}), Ok(()));
        assert_eq!(single(fall_out, |b, x| b.edge(x, EdgeKind::Fallthrough, Va(0x108))), mismatch);
        assert_eq!(single(BlockEnd::FallOut { target: Va(0x200) }, |_, _| {}), mismatch);
        let cond_fall_out = BlockEnd::CondFallOut { target: Va(0x108) };
        assert_eq!(single(cond_fall_out, |b, x| b.edge(x, EdgeKind::CondTaken, Va(0x200))), Ok(()));
        assert_eq!(single(cond_fall_out, |b, x| b.edge(x, EdgeKind::CondNotTaken, Va(0x108))), mismatch);
        assert_eq!(single(cond_fall_out, |_, _| {}), mismatch);
        let elsewhere = BlockEnd::CondFallOut { target: Va(0x300) };
        assert_eq!(single(elsewhere, |b, x| b.edge(x, EdgeKind::CondTaken, Va(0x200))), mismatch);
        for end in
            [BlockEnd::Return, BlockEnd::IndirectJump, BlockEnd::Trap, BlockEnd::Invalid, BlockEnd::Unknown]
        {
            assert_eq!(single(end, |_, _| {}), Ok(()));
            assert_eq!(single(end, |b, x| b.edge(x, EdgeKind::Jump, Va(0x200))), mismatch);
        }
        // ...and with wrong ones rejected.
        assert_eq!(
            single(BlockEnd::Fallthrough, |b, x| b.edge(x, EdgeKind::Fallthrough, Va(0x200))),
            mismatch
        );
        assert_eq!(single(BlockEnd::Fallthrough, |_, _| {}), mismatch);
        assert_eq!(single(BlockEnd::Jump, |b, x| b.edge(x, EdgeKind::Fallthrough, Va(0x108))), mismatch);
        assert_eq!(single(cond_tail, |b, x| b.edge(x, EdgeKind::CondNotTaken, Va(0x200))), mismatch);
        let swapped = single(BlockEnd::CondJump, |b, x| {
            b.edge(x, EdgeKind::CondNotTaken, Va(0x108));
            b.edge(x, EdgeKind::CondTaken, Va(0x200));
        });
        assert_eq!(swapped, mismatch);
        assert_eq!(single(BlockEnd::Switch { table: FgTable::from_u32(0) }, |_, _| {}), mismatch);
        let wrong_case = single(BlockEnd::Jump, |b, x| {
            let table =
                b.jump_table(Va(0x900), EntryEncoding::absolute(8), Va(0x100), &[Va(0x200), Va(0x108)]);
            b.blocks[x.0 as usize].2 = BlockEnd::Switch { table };
            b.edge(x, EdgeKind::SwitchCase(0), Va(0x200));
            b.edge(x, EdgeKind::SwitchCase(1), Va(0x200));
        });
        assert_eq!(wrong_case, mismatch);
        let bad_table = single(BlockEnd::Return, |b, _| {
            b.jump_table(Va(0x900), EntryEncoding::absolute(3), Va(0x100), &[Va(0x200)]);
        });
        assert_eq!(bad_table, Err(E::BadTable { table_va: Va(0x900) }));
        let empty_table = single(BlockEnd::Return, |b, _| {
            b.jump_table(Va(0x900), EntryEncoding::absolute(4), Va(0x100), &[]);
        });
        assert_eq!(empty_table, Err(E::BadTable { table_va: Va(0x900) }));

        let dangling = single(BlockEnd::Jump, |b, x| b.edge(x, EdgeKind::Jump, Va(0x104)));
        assert_eq!(dangling, Err(E::EdgeTargetNotABlock { block: Va(0x100), target: Va(0x104) }));
        let overlap = single(BlockEnd::Return, |b, _| {
            b.block(Va(0x104), Va(0x106), BlockEnd::Return);
        });
        assert_eq!(overlap, Err(E::Overlap { block: Va(0x104) }));
        let duplicate = single(BlockEnd::Return, |b, _| {
            b.block(Va(0x200), Va(0x208), BlockEnd::Return);
        });
        assert_eq!(duplicate, Err(E::Overlap { block: Va(0x200) }));
        let empty = single(BlockEnd::Return, |b, _| {
            b.block(Va(0x300), Va(0x300), BlockEnd::Return);
        });
        assert_eq!(empty, Err(E::EmptyBlock { block: Va(0x300) }));
        let no_entry = single(BlockEnd::Return, |b, _| b.entry = Va(0x104));
        assert_eq!(no_entry, Err(E::EntryNotABlock { entry: Va(0x104) }));
    }

    #[test]
    fn validation_checks_call_sites() {
        use FuncGraphError as E;
        let call = |va: u64, noreturn: bool| CallSite { va: Va(va), target: None, noreturn };
        assert_eq!(
            single(BlockEnd::Return, |b, x| b.call(x, call(0x108, false))),
            Err(E::CallMisplaced { call: Va(0x108) })
        );
        let unordered = single(BlockEnd::Return, |b, x| {
            b.call(x, call(0x104, false));
            b.call(x, call(0x101, false));
        });
        assert_eq!(unordered, Err(E::CallMisplaced { call: Va(0x101) }));
        let mismatch = Err(E::NoReturnMismatch { block: Va(0x100) });
        assert_eq!(single(BlockEnd::Return, |b, x| b.call(x, call(0x100, true))), mismatch);
        assert_eq!(single(BlockEnd::NoReturnCall, |b, x| b.call(x, call(0x100, false))), mismatch);
        assert_eq!(single(BlockEnd::NoReturnCall, |_, _| {}), mismatch);
        let not_last = single(BlockEnd::NoReturnCall, |b, x| {
            b.call(x, call(0x100, true));
            b.call(x, call(0x104, true));
        });
        assert_eq!(not_last, mismatch);
        assert_eq!(single(BlockEnd::NoReturnCall, |b, x| b.call(x, call(0x103, true))), Ok(()));
        assert!(E::NoBlocks.to_string().contains("no block"));
    }
}
