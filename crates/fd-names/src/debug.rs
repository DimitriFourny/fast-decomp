//! Names from debug information: what the PDB and DWARF readers give, by address.
//!
//! Only names and parameters are read (`docs/internals/NAMES.md`, "Debug information"): function names
//! and their parameter names, counts and type names, and the names of global variables.

/// Where a debug name comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugSource {
    Pdb,
    Dwarf,
}

impl DebugSource {
    pub fn name(self) -> &'static str {
        match self {
            DebugSource::Pdb => "pdb",
            DebugSource::Dwarf => "dwarf",
        }
    }
}

/// How a parameter is passed, as far as its type says (for mapping declaration order to
/// argument registers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParamClass {
    /// Integer, pointer, enum, `bool`.
    Int,
    /// `float`, `double`.
    Float,
    /// Anything else (structures, `long double`, unknown types).
    #[default]
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugParam {
    /// Empty when the debug information gives no name.
    pub name: String,
    /// The type as C text (`char const*`, `struct sqlite3*`); empty when unknown.
    pub ty: String,
    pub class: ParamClass,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugFunction {
    /// Entry address at the image's preferred base.
    pub va: u64,
    /// The name the debug information gives: a linkage (mangled) name when it has one, else
    /// the (possibly qualified) source name.
    pub name: String,
    /// The parameters in declaration order, when the debug information lists them.
    pub params: Option<Vec<DebugParam>>,
    /// The return type as C text; empty when unknown.
    pub ret: String,
    /// The function takes a variable argument list.
    pub variadic: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugData {
    pub va: u64,
    pub name: String,
}

/// What was read from one debug file.
#[derive(Clone, Debug)]
pub struct DebugInfo {
    pub source: DebugSource,
    /// Sorted by address, one per address (the first in file order wins).
    pub functions: Vec<DebugFunction>,
    /// Sorted by address, one per address.
    pub data: Vec<DebugData>,
    /// What the reader skipped or could not use (for the session's warnings).
    pub notes: Vec<String>,
}

impl DebugInfo {
    pub fn new(source: DebugSource) -> DebugInfo {
        DebugInfo { source, functions: Vec::new(), data: Vec::new(), notes: Vec::new() }
    }

    /// Sorts by address and keeps the first record of each address.
    pub fn finish(&mut self) {
        self.functions.sort_by_key(|f| f.va);
        self.functions.dedup_by_key(|f| f.va);
        self.data.sort_by_key(|d| d.va);
        self.data.dedup_by_key(|d| d.va);
    }

    pub fn function_at(&self, va: u64) -> Option<&DebugFunction> {
        let i = self.functions.binary_search_by_key(&va, |f| f.va).ok()?;
        self.functions.get(i)
    }

    pub fn data_at(&self, va: u64) -> Option<&DebugData> {
        let i = self.data.binary_search_by_key(&va, |d| d.va).ok()?;
        self.data.get(i)
    }
}
