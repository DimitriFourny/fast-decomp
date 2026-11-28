//! Recognising statically linked library functions by their code (docs/internals/LIBID.md).
//!
//! [`sig`] computes a function's signature, [`file`] reads, writes and merges signature files,
//! [`build`] makes them from programs with names (a PDB, symbols), [`matcher`] names a
//! program's functions from them, [`toolset`] reads which toolset made a program and picks the
//! files that apply, [`truth`] measures names against a PDB.

pub mod build;
pub mod file;
pub mod hash;
pub mod matcher;
pub mod shipped;
pub mod sig;
pub mod toolset;
pub mod truth;
