//! Control-flow structuring: the CFG of an SSA function becomes a region tree (sequences, `if`,
//! loops, `switch`, and labelled `goto`s as the fallback) that an emitter prints as structured
//! code. `docs/STRUCTURE.md` describes the tree, the algorithm and the guarantees.
//!
//! ```
//! use fd_ir::{Cfg, DomTree, test_isa::ISA};
//! use fd_structure::{Regions, StructureScratch, dump, structure, verify_regions};
//!
//! let func = fd_ir::parse(
//!     "func @0x1000 isa=test form=ssa {
//!      b0:
//!        v0:64 = entryreg r1
//!        v1:64 = const 0
//!        v2:1 = eq v0, v1
//!        branch v2, b1, b2
//!      b1:
//!        store v0, v0
//!        jump b2
//!      b2:
//!        return []
//!      }",
//!     &ISA,
//! )
//! .unwrap();
//! let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
//! cfg.compute(&func);
//! dom.compute(&func, &cfg);
//! let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());
//! structure(&func, &cfg, &dom, &mut regions, &mut scratch);
//! verify_regions(&func, &cfg, &regions).unwrap();
//! assert_eq!(dump(&func, &regions), "if (b0) {\n  b1\n}\nb2 return\n");
//! ```

// The unit tests share the helpers of the integration tests, which name this crate.
#[cfg(test)]
extern crate self as fd_structure;

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

mod build;
mod dump;
mod loops;
mod metrics;
mod purity;
mod refine;
mod regions;
mod resolve;
mod verify;

use fd_ir::{Cfg, DomTree, Function};

pub use build::{MAX_COND_DEPTH, StructureScratch};
pub use dump::dump;
pub use loops::{LoopForest, LoopId};
pub use metrics::Metrics;
pub use purity::condition_blocks;
pub use regions::{Case, Cond, CondExit, CondId, LoopForm, LoopInfo, Node, NodeId, Regions, Transfer};
pub use verify::{RegionError, RegionErrorKind, verify_regions};

/// Knobs of [`structure_with`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Options {
    /// Deepest nesting of a node (0 is the function body's own level). A body that would nest
    /// deeper is laid out at the end of the enclosing loop body or of the function and reached
    /// by a `goto`; a loop that would nest deeper is not formed. This bounds the recursion of
    /// everything that walks the tree.
    pub max_depth: u32,
    /// Functions with more reachable blocks are not structured: the body is the list of blocks
    /// in reverse postorder with `goto`s ([`Regions::is_flat`]).
    pub max_blocks: usize,
    /// Fold condition-only blocks into `&&` / `||` conditions.
    pub short_circuit: bool,
    /// Give every way into a small block that ends the function its own copy of the block
    /// ([`Regions::is_copy`]) instead of a jump to a shared one.
    pub tail_copies: bool,
}

impl Options {
    pub const DEFAULT: Options =
        Options { max_depth: 96, max_blocks: usize::MAX, short_circuit: true, tail_copies: true };
}

impl Default for Options {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Structures `func` (SSA form) into `out` with the default [`Options`].
///
/// `cfg` and `dom` must be up to date for `func`. The function is only read. `out` and `scratch`
/// are overwritten and keep their allocations, so one pair serves every function of a thread.
/// Never fails: a function that does not fit structured control flow gets `goto`s.
pub fn structure(
    func: &Function,
    cfg: &Cfg,
    dom: &DomTree,
    out: &mut Regions,
    scratch: &mut StructureScratch,
) {
    structure_with(func, cfg, dom, &Options::DEFAULT, out, scratch);
}

/// [`structure`] with explicit options.
pub fn structure_with(
    func: &Function,
    cfg: &Cfg,
    dom: &DomTree,
    options: &Options,
    out: &mut Regions,
    scratch: &mut StructureScratch,
) {
    out.reset(func);
    let mut builder = build::Builder { func, cfg, dom, opts: options, out, s: scratch };
    builder.read_terminators();
    if cfg.rpo().len() > options.max_blocks {
        builder.run_flat();
    } else {
        builder.s.no_branching = false;
        builder.run();
        if builder.s.copy_failed {
            // A test copied with a tail sits too deep to nest its arms; copy chains only.
            builder.out.reset(func);
            builder.s.no_branching = true;
            builder.run();
        }
    }
    builder.emit_unreachable();
    resolve::Resolver { func, out, s: scratch, breakable: NodeId::NONE, loop_: NodeId::NONE }.run();
    if out.flat {
        return;
    }
    let mut refiner = refine::Refiner {
        func,
        out,
        max_depth: options.max_depth,
        next_in: &mut scratch.next_in,
        height: &mut scratch.height,
        exits: &mut scratch.exits,
        changed: false,
    };
    refiner.run();
    if refiner.changed {
        resolve::Resolver { func, out, s: scratch, breakable: NodeId::NONE, loop_: NodeId::NONE }.run();
    }
}
