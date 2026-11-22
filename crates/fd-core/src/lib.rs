//! Foundation types shared by every fast-decomp crate: addresses, dense ids and the containers
//! indexed by them, bitsets, diagnostics and the decoded function graph ([`FuncGraph`]).
//!
//! Nothing here knows about an instruction set, a file format or the IR.

mod addr;
mod bitset;
mod diag;
mod func_graph;
mod idx;
mod pool;
pub mod prof;

pub use addr::{Rva, Va};
pub use bitset::{BitSet, FixedBitSet};
pub use diag::{DiagCode, Diagnostic, Severity};
pub use func_graph::{
    BlockEnd, CallSite, EdgeKind, EntryEncoding, FgBlock, FgBlockData, FgEdge, FgTable, FuncGraph,
    FuncGraphBuilder, FuncGraphError, JumpTable, PendingBlock,
};
pub use idx::{Idx, IdxVec, SecondaryMap};
pub use pool::{ListPool, ListRef, Worklist};
