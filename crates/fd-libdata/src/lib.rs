//! Library knowledge for the decompiler: prototypes of imported functions, record layouts,
//! `noreturn` facts, named constants and imported data symbols of the system libraries, per ABI.
//! See docs/internals/LIBDATA.md.

mod abi;
mod constants;
pub mod ctype;
mod data;
mod families;
pub mod format;
mod hash;
mod library;
mod noreturn;

pub use abi::{Abi, FloatKind, IntKind, IntLayout, Layout};
pub use constants::ConstantSet;
pub use ctype::{Scalar, Sig, SigId, Symbol, Type, TypeId, TypeTable};
pub use data::{Source, sources};
pub use format::{ArgRule, ArgRuleKind, ConstantKind, Field, Param};
pub use library::{CallConv, DataError, Declaration, Library, Prototype, Record, Variable};
