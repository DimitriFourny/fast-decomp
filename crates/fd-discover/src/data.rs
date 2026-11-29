//! The compact records one explored function is made of. `Program` stores the same records in
//! program-wide arrays; a `fd_core::FuncGraph` is built from them on demand.

use fd_core::{DiagCode, EntryEncoding};

use crate::code::NONE;

/// Set in a stored target to say that the low bits are an import index, not an RVA.
pub(crate) const IMPORT_TAG: u32 = 1 << 31;

/// How a block ends. Finer than `fd_core::BlockEnd` where discovery itself needs the difference.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Kind {
    Fallthrough,
    /// Payload: target.
    Jump,
    /// Payload: taken target.
    CondJump,
    /// Payload: taken target, outside the function.
    CondTail,
    /// Payload: table index in the function.
    Switch,
    Return,
    /// Payload: target, `NONE`, or `IMPORT_TAG | import` for a jump through an import slot.
    TailCall,
    /// The next address belongs to another function. Payload: that address.
    FallInto,
    /// Conditional jump inside the function (payload: taken target) whose not-taken successor,
    /// the block's end, belongs to another function.
    CondFallOut,
    IndirectJump,
    /// `ud2` and other traps execution never continues after.
    TrapUndefined,
    /// `int3`, `hlt`: a debugger may continue.
    TrapBreak,
    NoReturnCall,
    Invalid,
    Unknown,
    /// Conditional jump both of whose ways leave the function: payload: the taken target; the
    /// not-taken successor, the block's end, belongs to another function. `Unknown` in the
    /// graph (no block end says it), but both targets are exits for the boundary rules.
    CondOut,
}

impl Kind {
    fn from_u8(raw: u8) -> Kind {
        const ALL: [Kind; 16] = [
            Kind::Fallthrough,
            Kind::Jump,
            Kind::CondJump,
            Kind::CondTail,
            Kind::Switch,
            Kind::Return,
            Kind::TailCall,
            Kind::FallInto,
            Kind::CondFallOut,
            Kind::IndirectJump,
            Kind::TrapUndefined,
            Kind::TrapBreak,
            Kind::NoReturnCall,
            Kind::Invalid,
            Kind::Unknown,
            Kind::CondOut,
        ];
        ALL.get(usize::from(raw)).copied().unwrap_or(Kind::Unknown)
    }
}

/// Longest block stored; a longer straight-line run is cut into `Fallthrough` blocks.
pub(crate) const MAX_BLOCK_LEN: u32 = (1 << 24) - 1;

/// A basic block: 16 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Block {
    pub start: u32,
    /// Length in the low 24 bits, [`Kind`] in the high 8.
    len_kind: u32,
    pub payload: u32,
    /// Index one past the block's last call site in the function's call list; the block's calls
    /// start where the previous block's end.
    pub calls_end: u32,
}

impl Block {
    pub fn new(start: u32, end: u32, kind: Kind, payload: u32, calls_end: u32) -> Block {
        let len = (end - start).min(MAX_BLOCK_LEN);
        Block { start, len_kind: len | (kind as u32) << 24, payload, calls_end }
    }

    pub fn end(&self) -> u32 {
        self.start + (self.len_kind & MAX_BLOCK_LEN)
    }

    pub fn kind(&self) -> Kind {
        Kind::from_u8((self.len_kind >> 24) as u8)
    }

    pub fn set_kind(&mut self, kind: Kind) {
        self.len_kind = (self.len_kind & MAX_BLOCK_LEN) | (kind as u32) << 24;
    }

    /// A tail call through an import slot.
    pub fn is_import_jump(&self) -> bool {
        self.kind() == Kind::TailCall && self.payload != NONE && self.payload & IMPORT_TAG != 0
    }

    /// The addresses a direct jump, tail call or fall-in of this block leads to outside the
    /// function: none, one, or two for a conditional jump both of whose ways leave.
    pub fn exit_targets(&self) -> [Option<u32>; 2] {
        let payload = (self.payload != NONE && self.payload & IMPORT_TAG == 0).then_some(self.payload);
        match self.kind() {
            Kind::CondFallOut => [Some(self.end()), None],
            Kind::CondTail | Kind::TailCall | Kind::FallInto => [payload, None],
            Kind::CondOut => [payload, Some(self.end())],
            _ => [None, None],
        }
    }
}

/// A call site: 8 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Call {
    pub va: u32,
    /// Callee RVA, `NONE` for an indirect call, or `IMPORT_TAG | import` for a call through an
    /// import slot.
    pub target: u32,
}

impl Call {
    pub fn direct(&self) -> Option<u32> {
        (self.target != NONE && self.target & IMPORT_TAG == 0).then_some(self.target)
    }

    pub fn import(&self) -> Option<u32> {
        (self.target != NONE && self.target & IMPORT_TAG != 0).then_some(self.target & !IMPORT_TAG)
    }
}

/// A recovered jump table of one function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TableRec {
    pub table_va: u64,
    pub entry: EntryEncoding,
    pub load_va: u32,
    /// Range in the function's `table_targets`.
    pub targets_start: u32,
    pub targets_len: u32,
    /// Address of the jump instruction.
    pub jump: u32,
    pub truncated: bool,
    /// `TableProof::extent`.
    pub extent: [(u64, u64); 2],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Diag {
    pub code: DiagCode,
    pub at: u32,
    pub what: &'static str,
}

/// Facts about a whole explored function.
pub(crate) mod flag {
    /// A block ends `Invalid`.
    pub const INVALID: u16 = 1 << 0;
    /// A block ends `Unknown`.
    pub const UNKNOWN: u16 = 1 << 1;
    /// An instruction user-mode compiled code does not contain was decoded.
    pub const SUSPICIOUS: u16 = 1 << 2;
    /// A jump or fall-in leads to an address that is no function entry.
    pub const DANGLING: u16 = 1 << 3;
    /// An indirect jump stayed unresolved.
    pub const UNRESOLVED: u16 = 1 << 4;
    /// A jump table was cut at the first implausible entry (heuristic).
    pub const TRUNCATED_TABLE: u16 = 1 << 5;
    /// Jump-table recovery was abandoned for the function (proofs kept failing revalidation).
    pub const TABLES_OFF: u16 = 1 << 6;
    /// Code on a path from the entry releases stack it did not allocate (`add rsp`, `pop`,
    /// `leave` at depth zero): the entry is not where a call or tail call enters.
    pub const UNDERFLOW: u16 = 1 << 7;
}

/// The payload of an `IndirectJump` block: what the failed proof saw.
pub(crate) mod unresolved {
    /// A load from a table at a constant address feeds the target.
    pub const TABLE_LIKE: u32 = 1;
    /// The target has the shape of a code pointer only (`JumpProof::Unresolved::pointer`).
    pub const POINTER: u32 = 2;

    pub fn encode(table_like: bool, pointer: bool) -> u32 {
        (u32::from(table_like) * TABLE_LIKE) | (u32::from(pointer) * POINTER)
    }
}

/// Everything discovery keeps about one explored function.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(crate) struct FuncData {
    /// Sorted by start, disjoint.
    pub blocks: Vec<Block>,
    /// Sorted by address.
    pub calls: Vec<Call>,
    pub tables: Vec<TableRec>,
    pub table_targets: Vec<u32>,
    /// Executable addresses the code materialises as values (function-pointer candidates).
    pub refs: Vec<u32>,
    /// Entries of other (weakly evidenced) functions that kept a jump table from being
    /// accepted; if those fragments turn out to belong to this function the table resolves.
    pub blocked: Vec<u32>,
    /// `(jump instruction, import)` for jumps through an import slot.
    pub import_jumps: Vec<(u32, u32)>,
    /// Jumps through an import slot that do not return because of an argument
    /// (`TerminateProcess` of the current process). Sorted.
    pub noreturn_tails: Vec<u32>,
    pub diags: Vec<Diag>,
    /// Instructions decoded for the final graph.
    pub insns: u32,
    /// Unresolved indirect jumps fed by an indexed load (missed tables) and the others.
    pub unresolved_table_like: u32,
    pub unresolved_other: u32,
    /// Indirect jumps classified as tail calls through a code pointer.
    pub indirect_tail_calls: u32,
    /// `(target, stack depth)` of every jump, conditional jump or fall-in to another
    /// function (or to an address that is no entry), in block order; the depth is
    /// `depth::UNKNOWN` when not known.
    pub exits: Vec<(u32, i32)>,
    /// Targets of jumps inside the function that leave with the stack at the entry depth for
    /// an address where a linker places functions (`Ctx::follows_function_fill`): code entered
    /// as a function is entered, which the driver makes functions of (`Source::TailTarget`).
    /// Sorted.
    pub tail_targets: Vec<u32>,
    /// Blocks that leave the function (exits, tail calls through pointers, unresolved indirect
    /// jumps) at an unknown depth, and at a known depth other than zero.
    pub exits_depth_unknown: u32,
    pub exits_on_frame: u32,
    pub flags: u16,
}

impl FuncData {
    /// Whether the function decoded without anything that speaks against it being code: what
    /// a low-confidence candidate must satisfy.
    pub fn is_clean(&self) -> bool {
        let bad = flag::INVALID | flag::UNKNOWN | flag::SUSPICIOUS | flag::TABLES_OFF;
        !self.blocks.is_empty() && self.flags & bad == 0
    }

    pub fn block_at(&self, start: u32) -> Option<usize> {
        self.blocks.binary_search_by_key(&start, |b| b.start).ok()
    }

    pub fn calls_of(&self, block: usize) -> &[Call] {
        let start = block.checked_sub(1).map_or(0, |prev| self.blocks[prev].calls_end as usize);
        let end = self.blocks[block].calls_end as usize;
        self.calls.get(start..end).unwrap_or(&[])
    }

    pub fn table_targets_of(&self, table: u32) -> &[u32] {
        let Some(rec) = self.tables.get(table as usize) else { return &[] };
        let (start, len) = (rec.targets_start as usize, rec.targets_len as usize);
        self.table_targets.get(start..start + len).unwrap_or(&[])
    }
}
