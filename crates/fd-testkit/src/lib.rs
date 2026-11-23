//! Test infrastructure of fast-decomp (dev-only). See `docs/internals/TESTKIT.md`.
//!
//! - [`native`]: executes one machine instruction on the host CPU from a given state.
//! - [`state`], [`mem`]: the CPU state and memory image exchanged with it.
//! - [`generate`]: instruction instances and matching random states, from a seed.
//! - [`flags`]: which flags an instruction reads, writes and leaves undefined.
//! - [`cpu`]: which instruction-set extensions the host can execute.
//! - [`layout`]: the standard code / data / stack layout of a single-instruction test.
//! - [`x86`]: decode-and-print helpers over `iced-x86`.
//! - [`corpus`], [`cc`], [`oracle`]: the external corpus, C fixtures compiled on demand, and
//!   `objdump` as a decoding oracle.
//! - [`rng`]: the deterministic PRNG everything random draws from.

pub mod cc;
pub mod corpus;
pub mod cpu;
pub mod flags;
pub mod generate;
pub mod layout;
pub mod mem;
pub mod native;
pub mod oracle;
pub mod rng;
pub mod state;
pub mod x86;

/// The exact `iced-x86` this crate was built with, for tests that exchange its types with us.
pub use iced_x86;
pub use layout::Layout;
pub use mem::{MemChange, Memory, Perm, Region};
pub use native::{Fault, NativeRunner, Outcome, Signal};
pub use rng::Rng;
pub use state::{CpuState, StateDiff};
