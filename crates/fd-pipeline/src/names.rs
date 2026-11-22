//! One name resolver for the whole program: functions, imports, data symbols, string literals.
//!
//! Nothing is cached: every answer is a binary search in the image's or the program's tables,
//! so the resolver costs no memory and can be shared by every worker.

use std::fmt;

use fd_core::Va;
use fd_discover::{FuncId, Program};
use fd_image::{Image, Import, SymbolKind};

/// Shortest string literal the resolver reports, in bytes (without the terminating NUL).
pub const MIN_STRING_LEN: usize = 4;
/// Longest string literal the resolver looks for; a longer run is not reported.
pub const MAX_STRING_LEN: usize = 4096;

/// Resolves addresses to names. Cheap to copy.
#[derive(Clone, Copy)]
pub struct Names<'s> {
    image: &'s Image,
    program: &'s Program,
}

/// The display name of a function, without allocation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FuncName<'s> {
    /// The raw symbol or export name at the entry (no demangling yet).
    Symbol(&'s str),
    /// An import stub or thunk: the name of the import it forwards to.
    Import(ImportName<'s>),
    /// No name: `sub_<hex address>`.
    Sub(Va),
}

/// The name of an import: its symbol name, or `ordinal_<n>` for a PE import by ordinal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImportName<'s> {
    pub name: &'s str,
    pub ordinal: Option<u32>,
    pub library: &'s str,
}

impl fmt::Display for FuncName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FuncName::Symbol(name) => f.write_str(name),
            FuncName::Import(import) => import.fmt(f),
            FuncName::Sub(va) => write!(f, "sub_{:x}", va.0),
        }
    }
}

impl fmt::Display for ImportName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.name, self.ordinal) {
            ("", Some(ordinal)) => write!(f, "ordinal_{ordinal}"),
            ("", None) => f.write_str("import_unnamed"),
            (name, _) => f.write_str(name),
        }
    }
}

impl<'s> ImportName<'s> {
    pub(crate) fn of(import: Import<'s>) -> Self {
        ImportName { name: import.name, ordinal: import.ordinal, library: import.library }
    }
}

impl<'s> Names<'s> {
    pub fn new(image: &'s Image, program: &'s Program) -> Self {
        Names { image, program }
    }

    /// The name of function `id`: its symbol, else the import its thunk forwards to, else
    /// `sub_<hex>`.
    pub fn function(&self, id: FuncId) -> FuncName<'s> {
        let function = self.program.function(id);
        if let Some(name) = function.name() {
            return FuncName::Symbol(name);
        }
        if let Some(import) = function.thunk_import().and_then(|index| self.image.import_by_index(index)) {
            return FuncName::Import(ImportName::of(import));
        }
        FuncName::Sub(function.entry())
    }

    /// The name of the function that starts at `va`, if one does.
    pub fn function_at(&self, va: Va) -> Option<FuncName<'s>> {
        self.program.function_at(va).map(|id| self.function(id))
    }

    /// The import a call or jump instruction at `site` goes to.
    pub fn import_at(&self, site: Va) -> Option<ImportName<'s>> {
        let index = self.program.import_at(site)?;
        self.image.import_by_index(index).map(ImportName::of)
    }

    /// The import whose slot is at `va` (an IAT or GOT entry read by the code).
    pub fn import_slot(&self, va: Va) -> Option<ImportName<'s>> {
        self.image.import_by_slot(va.0).map(ImportName::of)
    }

    /// The name of the data symbol that starts exactly at `va`.
    pub fn data(&self, va: Va) -> Option<&'s str> {
        self.image.symbols_at(va.0).find(|symbol| symbol.kind == SymbolKind::Object).map(|symbol| symbol.name)
    }

    /// The bytes of the string literal at `va`, without its NUL: `va` is in a mapping that is
    /// readable and not writable, and the bytes from `va` up to the first NUL are at least
    /// [`MIN_STRING_LEN`] and at most [`MAX_STRING_LEN`] long, printable ASCII (tab, newline and
    /// carriage return included) or valid UTF-8 above ASCII.
    pub fn string_literal(&self, va: Va) -> Option<&'s [u8]> {
        let mapping = self.image.mapping_at(va.0)?;
        if !mapping.perm.readable() || mapping.perm.writable() {
            return None;
        }
        let bytes = self.image.bytes_from(va.0)?;
        let window = &bytes[..bytes.len().min(MAX_STRING_LEN + 1)];
        let len = window.iter().position(|&b| b == 0)?;
        let text = &window[..len];
        (len >= MIN_STRING_LEN && is_printable(text)).then_some(text)
    }
}

fn is_printable(text: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(text) else { return false };
    text.chars().all(|c| matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{7f}' && !c.is_control()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_text() {
        assert!(is_printable(b"hello world\n"));
        assert!(is_printable("caf\u{e9} \u{2192}".as_bytes()));
        assert!(!is_printable(b"bell\x07"));
        assert!(!is_printable(b"del\x7f"));
        assert!(!is_printable(b"\xff\xfe"));
        assert!(!is_printable("c1\u{85}".as_bytes()));
    }

    #[test]
    fn display_names() {
        assert_eq!(FuncName::Sub(Va(0x401a30)).to_string(), "sub_401a30");
        assert_eq!(FuncName::Symbol("main").to_string(), "main");
        let ordinal = ImportName { name: "", ordinal: Some(17), library: "WS2_32.dll" };
        assert_eq!(FuncName::Import(ordinal).to_string(), "ordinal_17");
    }
}
