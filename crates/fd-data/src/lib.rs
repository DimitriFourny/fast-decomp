//! Program-level data knowledge: which bytes are constant, the strings, globals and vtables of
//! an image, and the cross references between them and the functions. See `docs/internals/DATA.md`.
//!
//! - [`View`]: what is read of the image (mappings, sections, slots, functions, symbols);
//! - [`View::read_constant`]: the bytes a running program reads as the image holds them
//!   (premise P5), behind the simplifier's `ConstMemory`;
//! - [`strings`]: the string runs of the data sections;
//! - [`vtables`]: tables of virtual functions;
//! - [`scan`]: the addresses one function's IR uses and how;
//! - [`DataIndex`]: everything merged, for the whole program;
//! - [`VcallIndex`]: the virtual call sites, by caller and by (class, slot).

mod constant;
pub mod index;
pub mod scan;
pub mod strings;
pub mod vcalls;
mod view;
pub mod vtables;

pub use index::{DataIndex, Global, StringEntry, Xref};
pub use scan::{RefKinds, Use, scan_function};
pub use strings::{Encoding, Run};
pub use vcalls::{VcallIndex, VcallSite};
pub use view::{Region, Section, Symbol, View, Word};
pub use vtables::{CodeUse, Evidence, FindOptions, Vtable, VtableEntry, Vtables};
