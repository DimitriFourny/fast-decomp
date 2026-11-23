//! SSA construction and simplification. `docs/internals/OPT.md` describes the algorithms and lists every
//! rewrite rule with its side condition; `docs/ARCHITECTURE.md` gives this crate's role.
//!
//! - [`build_ssa`]: register form to SSA form.
//! - [`simplify`]: SSA form to a fixpoint of the rewrite rules.
//! - [`optimize`]: both, then compaction; what the pipeline calls per function.
//! - [`equiv`]: equivalence checking by execution (validity check V3), for this crate's tests
//!   and for every other crate with a pass.
//! - [`gen`](mod@r#gen): random lifter-shaped functions, for tests and benchmarks.

mod cond;
pub mod equiv;
pub mod r#gen;
mod merge;
mod params;
mod simplify;
mod split;
mod ssa;
mod undo;
mod unthread;

use fd_ir::{Function, RegId};

pub use simplify::{ConstMemory, RuleKind, SimplifyScratch, SimplifyStats, simplify, simplify_with};
pub use ssa::{SsaScratch, build_ssa, build_ssa_with};
pub use unthread::{Copies, UnthreadScratch, UnthreadStats, unthread, unthread_structured};

/// Reusable state of [`optimize`]: one per worker thread serves every function, and in steady
/// state nothing is allocated.
#[derive(Default)]
pub struct OptScratch {
    pub ssa: SsaScratch,
    pub simplify: SimplifyScratch,
    /// The function compaction writes into before it is swapped with the caller's.
    spare: Option<Function>,
}

impl OptScratch {
    pub fn new() -> Self {
        Self::default()
    }
}

/// What [`optimize`] did to one function.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct OptStats {
    /// Instructions and blocks of the register-form input.
    pub input_insts: u32,
    pub input_blocks: u32,
    /// Instructions after SSA construction, before simplification.
    pub ssa_insts: u32,
    /// Instructions and blocks of the result.
    pub output_insts: u32,
    pub output_blocks: u32,
    pub simplify: SimplifyStats,
}

/// Builds SSA form, simplifies to a fixpoint and compacts: afterwards `func` has no tombstones
/// and its ids are dense in layout order.
pub fn optimize(func: &mut Function, scratch: &mut OptScratch) -> OptStats {
    optimize_with(func, scratch, None, &[])
}

/// [`optimize`] with the bytes `memory` proves constant (see [`simplify_with`]) and the
/// registers the calling convention gives a fixed value at entry (`AbiDesc::entry_values`, see
/// [`build_ssa_with`]).
pub fn optimize_with(
    func: &mut Function,
    scratch: &mut OptScratch,
    memory: Option<&dyn ConstMemory>,
    entry_values: &[(RegId, u64)],
) -> OptStats {
    let mut stats = OptStats {
        input_insts: func.num_live_insts() as u32,
        input_blocks: func.num_live_blocks() as u32,
        ..OptStats::default()
    };
    let t = fd_core::phase!("opt.ssa");
    build_ssa_with(func, &mut scratch.ssa, entry_values);
    drop(t);
    stats.ssa_insts = func.num_live_insts() as u32;
    let t = fd_core::phase!("opt.simplify");
    stats.simplify = simplify_with(func, &mut scratch.simplify, memory);
    drop(t);
    let _t = fd_core::phase!("opt.compact");
    stats.output_insts = func.num_live_insts() as u32;
    stats.output_blocks = func.num_live_blocks() as u32;
    // Construction and simplification leave tombstones for more than a third of the ids of any
    // real function; a copy is cheaper than what every later pass would pay for the holes.
    if func.num_live_insts() < func.num_insts() || func.num_live_blocks() < func.num_blocks() {
        let spare = scratch.spare.get_or_insert_with(|| Function::new(func.isa()));
        func.compact_into(spare);
        core::mem::swap(func, spare);
    }
    stats
}
