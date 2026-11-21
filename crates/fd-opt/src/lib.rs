//! SSA construction and simplification. `docs/OPT.md` describes the algorithms and lists every
//! rewrite rule with its side condition; `docs/DESIGN.md` gives this crate's role.

pub mod equiv;
pub mod r#gen;
mod params;
mod ssa;

pub use ssa::{SsaScratch, build_ssa};
