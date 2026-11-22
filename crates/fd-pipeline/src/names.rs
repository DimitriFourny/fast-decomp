//! One name resolver for the whole program: functions, imports, data symbols, string literals;
//! and the session's name table (`docs/NAMES.md`): every name demangled once, its short form and
//! the C identifier the text spells it as.
//!
//! The table is built on first use, in parallel; afterwards every answer is a binary search or
//! an index, and allocates nothing.

use std::collections::HashSet;
use std::fmt;

use fd_core::Va;
use fd_discover::{FuncId, Program};
use fd_image::{Format, Image, Import, SymbolKind};
use fd_names::debug::{DebugFunction, DebugInfo, DebugSource};
use fd_names::{Demangler, Kind, Scheme};

use crate::cnames::{is_reserved, unreserved, usable};

/// Shortest string literal the resolver reports, in bytes (without the terminating NUL).
pub const MIN_STRING_LEN: usize = 4;
/// Longest string literal the resolver looks for; a longer run is not reported.
pub const MAX_STRING_LEN: usize = 4096;

/// Resolves addresses to names. Cheap to copy.
#[derive(Clone, Copy)]
pub struct Names<'s> {
    image: &'s Image,
    program: &'s Program,
    table: &'s NameTable,
}

/// The display name of a function, without allocation: what the image (or its debug
/// information) calls it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FuncName<'s> {
    /// The raw (mangled) name: of a symbol or an export at the entry, else of the debug
    /// information.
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

/// Where a function's name comes from (its trust: the image's own tables first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameSource {
    /// The symbol table (ELF `.symtab`/`.dynsym`, COFF).
    Symbol,
    /// The export table.
    Export,
    /// An import stub or thunk, named after the import.
    Import,
    Pdb,
    Dwarf,
}

impl NameSource {
    pub fn name(self) -> &'static str {
        match self {
            NameSource::Symbol => "symbol",
            NameSource::Export => "export",
            NameSource::Import => "import",
            NameSource::Pdb => "pdb",
            NameSource::Dwarf => "dwarf",
        }
    }
}

/// Every form of one name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameForms<'s> {
    /// As the image or the debug information writes it.
    pub raw: &'s str,
    /// Demangled (`Rect::area() const`); the raw name when it is not mangled.
    pub full: &'s str,
    /// Without parameters and return type, long template arguments as `<…>` (`Rect::area`).
    pub short: &'s str,
    /// The C identifier the text uses (`Rect__area`), unique in the image.
    pub ident: &'s str,
    pub scheme: Scheme,
    pub kind: Kind,
}

/// A function's name in every form, and where it comes from; `forms` is `None` for a function
/// without a name (`sub_<hex>`) and an import by ordinal only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionName<'s> {
    pub forms: Option<NameForms<'s>>,
    pub source: Option<NameSource>,
}

/// A range of [`NameTable::text`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Span {
    start: u32,
    len: u32,
}

#[derive(Clone, Copy, Debug)]
struct Record {
    raw: Span,
    full: Span,
    short: Span,
    ident: Span,
    scheme: Scheme,
    kind: Kind,
}

const NONE: u32 = u32::MAX;

/// The names of the image, demangled, with their identifiers.
#[derive(Debug, Default)]
pub(crate) struct NameTable {
    text: String,
    /// Every distinct raw name, sorted.
    records: Vec<Record>,
    /// Per function: its record (`NONE`: no name) and source.
    functions: Vec<(u32, Option<NameSource>)>,
    /// The identifiers of functions and data objects that share their raw name with another
    /// one at a lower address (`foo_2`): by address.
    by_address: Vec<(u64, Span)>,
    /// Data names from the debug information, by address: their records.
    debug_data: Vec<(u64, u32)>,
}

/// The parameter list of a function as an identifier suffix: `(int, char const*)` →
/// `int_char_const_ptr`, `()` → `void`, `() const` → `void_const`; past
/// [`fd_names::MAX_SPELLED`] characters, or for anything else, `h` and the hash of the raw name.
fn disambiguator(params: &str, raw: &str, out: &mut String) {
    let start = out.len();
    if let Some(inner) = params.strip_prefix('(') {
        let close = inner.rfind(')').unwrap_or(inner.len());
        let (list, quals) = (&inner[..close], inner.get(close + 1..).unwrap_or(""));
        if list.trim().is_empty() || list.trim() == "void" {
            out.push_str("void");
        } else {
            fd_names::sanitize(list, out);
        }
        if !quals.trim().is_empty() {
            out.push('_');
            fd_names::sanitize(quals, out);
        }
        if out.len() - start <= 2 * fd_names::MAX_SPELLED {
            return;
        }
        out.truncate(start);
    }
    // A Rust legacy hash (`h0123456789abcdef`): its first 8 digits.
    if let Some(hash) = params.strip_prefix('h')
        && hash.len() == 16
    {
        out.push('h');
        out.push_str(&hash[..8]);
        return;
    }
    use std::fmt::Write as _;
    let _ = write!(out, "h{:08x}", fd_names::fnv1a(raw.as_bytes()));
}

/// One demangled name before identifiers are assigned.
struct Pending {
    record: Record,
    /// `params` and the candidate identifier, in the chunk's text.
    params: Span,
}

impl NameTable {
    fn str(&self, span: Span) -> &str {
        self.text.get(span.start as usize..(span.start + span.len) as usize).unwrap_or("")
    }

    fn forms(&self, index: u32) -> Option<NameForms<'_>> {
        let r = self.records.get(index as usize)?;
        Some(NameForms {
            raw: self.str(r.raw),
            full: self.str(r.full),
            short: self.str(r.short),
            ident: self.str(r.ident),
            scheme: r.scheme,
            kind: r.kind,
        })
    }

    fn find(&self, raw: &str) -> Option<u32> {
        self.records.binary_search_by(|r| self.str(r.raw).cmp(raw)).ok().map(|i| i as u32)
    }

    fn override_at(&self, va: u64) -> Option<&str> {
        let i = self.by_address.binary_search_by_key(&va, |e| e.0).ok()?;
        self.by_address.get(i).map(|&(_, span)| self.str(span))
    }

    /// Builds the table of every name the resolver can return: function names (symbols,
    /// exports, the import a thunk forwards to, debug names), import names, data symbols and
    /// debug data names. Demangling runs on `pool`.
    pub(crate) fn build(
        image: &Image,
        program: &Program,
        debug: Option<&DebugInfo>,
        pool: &rayon::ThreadPool,
    ) -> NameTable {
        let format = image.format();
        // Each function's raw name and its source.
        let mut function_names: Vec<(Option<&str>, Option<NameSource>)> =
            Vec::with_capacity(program.num_functions());
        for f in program.functions() {
            let entry = f.entry().0;
            let named = if let Some(name) = f.name() {
                let symbol = image.symbols_at(entry).any(|s| s.name == name);
                (Some(name), Some(if symbol { NameSource::Symbol } else { NameSource::Export }))
            } else if let Some(import) = f.thunk_import().and_then(|i| image.import_by_index(i)) {
                ((!import.name.is_empty()).then_some(import.name), Some(NameSource::Import))
            } else if let Some(d) = debug.and_then(|d| d.function_at(entry)) {
                (Some(d.name.as_str()), Some(debug_source(debug)))
            } else {
                (None, None)
            };
            function_names.push(named);
        }
        let mut raw: Vec<&str> = function_names.iter().filter_map(|(n, _)| *n).collect();
        raw.extend(image.imports().map(|i| i.name).filter(|n| !n.is_empty()));
        raw.extend(image.symbols().filter(|s| s.kind != SymbolKind::Function).map(|s| s.name));
        if let Some(debug) = debug {
            raw.extend(debug.data.iter().map(|d| d.name.as_str()));
        }
        raw.retain(|n| !n.is_empty());
        {
            use rayon::prelude::*;
            pool.install(|| raw.par_sort_unstable());
        }
        raw.dedup();

        let (mut table, params) = NameTable::demangle_all(&raw, format, pool);
        let mut taken = table.assign_identifiers(&params, format);
        table.functions = function_names
            .iter()
            .map(|&(name, source)| (name.and_then(|n| table.find(n)).unwrap_or(NONE), source))
            .collect();
        if let Some(debug) = debug {
            table.debug_data = debug.data.iter().filter_map(|d| Some((d.va, table.find(&d.name)?))).collect();
        }
        table.number_duplicates(image, program, &mut taken);
        table
    }

    /// Demangles every name, in chunks on the pool; the records keep the input's order. Also
    /// gives each record's parameter text (in the table's text).
    fn demangle_all(raw: &[&str], format: Format, pool: &rayon::ThreadPool) -> (NameTable, Vec<Span>) {
        use rayon::prelude::*;
        const CHUNK: usize = 2048;
        let chunks: Vec<(String, Vec<Pending>)> = pool.install(|| {
            raw.par_chunks(CHUNK)
                .map_init(Demangler::new, |d, names| {
                    let mut text = String::new();
                    let mut out = Vec::with_capacity(names.len());
                    let push = |text: &mut String, s: &str| {
                        let span = Span { start: text.len() as u32, len: s.len() as u32 };
                        text.push_str(s);
                        span
                    };
                    for &name in names {
                        let n = d.demangle(name, format);
                        let raw = push(&mut text, name);
                        // Equal forms share their bytes.
                        let full = if n.full == name { raw } else { push(&mut text, n.full) };
                        let short = if n.short == n.full { full } else { push(&mut text, n.short) };
                        let ident = if n.ident == name { raw } else { push(&mut text, n.ident) };
                        let params = push(&mut text, n.params);
                        out.push(Pending {
                            record: Record { raw, full, short, ident, scheme: n.scheme, kind: n.kind },
                            params,
                        });
                    }
                    (text, out)
                })
                .collect()
        });
        let mut table = NameTable::default();
        table.text.reserve(chunks.iter().map(|c| c.0.len()).sum());
        table.records.reserve(raw.len());
        let mut params: Vec<Span> = Vec::with_capacity(raw.len());
        for (text, pending) in chunks {
            let base = table.text.len() as u32;
            let shift = |s: Span| Span { start: s.start + base, len: s.len };
            for p in pending {
                let r = p.record;
                table.records.push(Record {
                    raw: shift(r.raw),
                    full: shift(r.full),
                    short: shift(r.short),
                    ident: shift(r.ident),
                    ..r
                });
                params.push(shift(p.params));
            }
            table.text.push_str(&text);
        }
        (table, params)
    }

    /// Gives every record its C identifier (`docs/NAMES.md`, "Identifiers"); returns the set
    /// of identifiers given.
    ///
    /// 1. A plain name that is a usable identifier is its own (`main`, `memcpy`).
    /// 2. Any other name gets the identifier its demangler spelled (`Rect__area`), with a `_`
    ///    after a reserved one.
    /// 3. When several names (other than ELF versions of one name) give the same identifier,
    ///    each one not of rule 1 gets `_` and its disambiguator: its parameter list spelled
    ///    (`Rect__area_int`, `Rect__area_void_const`), else a hash of the raw name.
    /// 4. What still collides gets `_2`, `_3`, … in the order of (identifier, rule 1 first,
    ///    name).
    ///
    /// Each step depends only on the names that give the same identifier, never on addresses or
    /// on unrelated names.
    fn assign_identifiers(&mut self, params: &[Span], format: Format) -> HashSet<String> {
        let n = self.records.len();
        // Per record: canonical name, candidate (in `bases`), whether rule 1 applies.
        let mut bases = String::new();
        let mut base: Vec<Span> = Vec::with_capacity(n);
        let mut fixed: Vec<bool> = Vec::with_capacity(n);
        for r in &self.records {
            let raw = self.str(r.raw);
            let canon = fd_names::canonical(raw, format);
            let is_fixed = r.scheme == Scheme::Plain && usable(canon);
            let start = bases.len() as u32;
            if is_fixed {
                bases.push_str(canon);
            } else {
                let ident = self.str(r.ident);
                if is_reserved(ident) {
                    bases.push_str(&unreserved(ident.to_string()));
                } else {
                    bases.push_str(ident);
                }
            }
            base.push(Span { start, len: bases.len() as u32 - start });
            fixed.push(is_fixed);
        }
        let base_of = |i: usize| {
            bases.get(base[i].start as usize..(base[i].start + base[i].len) as usize).unwrap_or("")
        };
        let canon_of = |i: usize| fd_names::canonical(self.str(self.records[i].raw), format);
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_unstable_by(|&a, &b| {
            (base_of(a), canon_of(a), self.str(self.records[a].raw)).cmp(&(
                base_of(b),
                canon_of(b),
                self.str(self.records[b].raw),
            ))
        });
        // Rules 1 to 3, per group of equal candidates; members with one canonical name are one
        // entity and share the identifier.
        let mut chosen: Vec<String> = vec![String::new(); n];
        let mut group = 0;
        while group < n {
            let b = base_of(order[group]);
            let mut end = group;
            while end < n && base_of(order[end]) == b {
                end += 1;
            }
            let members = &order[group..end];
            let entities = 1 + members.windows(2).filter(|w| canon_of(w[0]) != canon_of(w[1])).count();
            let mut k = 0;
            while k < members.len() {
                let first = members[k];
                let canon = canon_of(first);
                let mut name = String::from(b);
                if entities > 1 && !fixed[first] {
                    name.push('_');
                    disambiguator(self.str(params[first]), canon, &mut name);
                }
                let name = unreserved(name);
                while k < members.len() && canon_of(members[k]) == canon {
                    chosen[members[k]].clone_from(&name);
                    k += 1;
                }
            }
            group = end;
        }
        // Rule 4. Entities: the records of one canonical name (ELF versions of one symbol).
        let mut by_canon: Vec<usize> = (0..n).collect();
        by_canon.sort_unstable_by(|&a, &b| canon_of(a).cmp(canon_of(b)).then(a.cmp(&b)));
        let mut entities: Vec<(usize, usize)> = Vec::new();
        let mut start = 0;
        while start < n {
            let mut end = start + 1;
            while end < n && canon_of(by_canon[end]) == canon_of(by_canon[start]) {
                end += 1;
            }
            entities.push((start, end));
            start = end;
        }
        let rep = |e: &(usize, usize)| by_canon[e.0];
        entities.sort_unstable_by(|x, y| {
            let (a, b) = (rep(x), rep(y));
            (chosen[a].as_str(), !fixed[a], canon_of(a)).cmp(&(chosen[b].as_str(), !fixed[b], canon_of(b)))
        });
        let mut taken: HashSet<String> = chosen.iter().cloned().collect();
        let mut i = 0;
        while i < entities.len() {
            let name = chosen[rep(&entities[i])].clone();
            let mut j = i + 1;
            let mut suffix = 2;
            while j < entities.len() && chosen[rep(&entities[j])] == name {
                let fresh = loop {
                    let candidate = unreserved(format!("{name}_{suffix}"));
                    suffix += 1;
                    if !taken.contains(&candidate) {
                        break candidate;
                    }
                };
                let (start, end) = entities[j];
                for &m in &by_canon[start..end] {
                    chosen[m].clone_from(&fresh);
                }
                taken.insert(fresh);
                j += 1;
            }
            i = j;
        }
        for (r, name) in self.records.iter_mut().zip(&chosen) {
            let current = self.text.get(r.ident.start as usize..(r.ident.start + r.ident.len) as usize);
            if current != Some(name.as_str()) {
                r.ident = Span { start: self.text.len() as u32, len: name.len() as u32 };
                self.text.push_str(name);
            }
        }
        taken
    }

    /// Functions and data objects at different addresses with the same raw name (static
    /// functions of two files): the one at the lowest address keeps the identifier, the others
    /// get `_2`, `_3`, … by address. Import thunks are the import and keep its identifier.
    fn number_duplicates(&mut self, image: &Image, program: &Program, taken: &mut HashSet<String>) {
        let mut items: Vec<(u32, u64)> = Vec::new();
        for f in program.functions() {
            let (record, source) = self.functions[f.id().index()];
            if record != NONE && source != Some(NameSource::Import) {
                items.push((record, f.entry().0));
            }
        }
        for s in image.symbols().filter(|s| s.kind != SymbolKind::Function) {
            if let Some(record) = self.find(s.name) {
                items.push((record, s.va));
            }
        }
        items.extend(self.debug_data.iter().map(|&(va, record)| (record, va)));
        items.sort_unstable();
        items.dedup();
        let mut by_address = Vec::new();
        let mut i = 0;
        while i < items.len() {
            let record = items[i].0;
            let mut j = i + 1;
            let mut suffix = 2;
            while j < items.len() && items[j].0 == record {
                let ident = self.forms(record).map_or("", |f| f.ident).to_string();
                let fresh = loop {
                    let candidate = unreserved(format!("{ident}_{suffix}"));
                    suffix += 1;
                    if !taken.contains(&candidate) {
                        break candidate;
                    }
                };
                let span = Span { start: self.text.len() as u32, len: fresh.len() as u32 };
                self.text.push_str(&fresh);
                taken.insert(fresh);
                by_address.push((items[j].1, span));
                j += 1;
            }
            i = j;
        }
        by_address.sort_unstable_by_key(|e| e.0);
        self.by_address = by_address;
    }
}

#[cfg(test)]
impl NameTable {
    /// A table of these raw names alone (no functions, no addresses).
    fn of(raw: &[&str], format: Format) -> NameTable {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().expect("a pool");
        let mut raw = raw.to_vec();
        raw.sort_unstable();
        raw.dedup();
        let (mut table, params) = NameTable::demangle_all(&raw, format, &pool);
        table.assign_identifiers(&params, format);
        table
    }

    fn ident(&self, raw: &str) -> &str {
        self.find(raw).and_then(|i| self.forms(i)).map_or("", |f| f.ident)
    }
}

fn debug_source(debug: Option<&DebugInfo>) -> NameSource {
    match debug.map(|d| d.source) {
        Some(DebugSource::Dwarf) => NameSource::Dwarf,
        _ => NameSource::Pdb,
    }
}

impl<'s> Names<'s> {
    pub(crate) fn new(image: &'s Image, program: &'s Program, table: &'s NameTable) -> Self {
        Names { image, program, table }
    }

    pub fn program(&self) -> &'s Program {
        self.program
    }

    /// The name of function `id`: its symbol, else the import its thunk forwards to, else its
    /// debug name, else `sub_<hex>`.
    pub fn function(&self, id: FuncId) -> FuncName<'s> {
        let function = self.program.function(id);
        match self.table.functions.get(id.index()).copied() {
            Some((_, Some(NameSource::Import))) => {
                if let Some(import) =
                    function.thunk_import().and_then(|index| self.image.import_by_index(index))
                {
                    return FuncName::Import(ImportName::of(import));
                }
            }
            Some((record, _)) if record != NONE => {
                if let Some(forms) = self.table.forms(record) {
                    return FuncName::Symbol(forms.raw);
                }
            }
            _ => {}
        }
        FuncName::Sub(function.entry())
    }

    /// Every form of function `id`'s name and where it comes from.
    pub fn function_name(&self, id: FuncId) -> FunctionName<'s> {
        let Some(&(record, source)) = self.table.functions.get(id.index()) else {
            return FunctionName { forms: None, source: None };
        };
        let mut forms = self.table.forms(record);
        if let Some(f) = forms.as_mut()
            && source != Some(NameSource::Import)
            && let Some(ident) = self.table.override_at(self.program.function(id).entry().0)
        {
            f.ident = ident;
        }
        FunctionName { forms, source }
    }

    /// The forms of a raw name the image uses (an import's, a data symbol's).
    pub fn forms(&self, raw: &str) -> Option<NameForms<'s>> {
        self.table.forms(self.table.find(raw)?)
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

    /// The raw name of the data object that starts exactly at `va`: a symbol, else a name from
    /// the debug information.
    pub fn data(&self, va: Va) -> Option<&'s str> {
        if let Some(symbol) = self.image.symbols_at(va.0).find(|symbol| symbol.kind == SymbolKind::Object) {
            return Some(symbol.name);
        }
        let i = self.table.debug_data.binary_search_by_key(&va.0, |e| e.0).ok()?;
        let &(_, record) = self.table.debug_data.get(i)?;
        self.table.forms(record).map(|f| f.raw)
    }

    /// The C identifier of the data object at `va`.
    pub fn data_ident(&self, va: Va) -> Option<&'s str> {
        let raw = self.data(va)?;
        if let Some(ident) = self.table.override_at(va.0) {
            return Some(ident);
        }
        self.forms(raw).map(|f| f.ident)
    }

    /// The forms of the name of the symbol at `va` that is not a function's (an object's
    /// first), else of the debug information's data name there.
    pub fn symbol_forms(&self, va: Va) -> Option<NameForms<'s>> {
        let mut at = self.image.symbols_at(va.0).filter(|s| s.kind != SymbolKind::Function);
        let first = at.next();
        let symbol =
            std::iter::once(first).flatten().chain(at).find(|s| s.kind == SymbolKind::Object).or(first);
        match symbol {
            Some(symbol) => {
                let mut forms = self.forms(symbol.name)?;
                if let Some(ident) = self.table.override_at(va.0) {
                    forms.ident = ident;
                }
                Some(forms)
            }
            None => self.data(va).and_then(|raw| self.forms(raw)),
        }
    }

    /// The identifier of [`symbol_forms`](Self::symbol_forms).
    pub fn symbol_ident(&self, va: Va) -> Option<&'s str> {
        self.symbol_forms(va).map(|f| f.ident)
    }

    /// The C identifier of an import (by its raw name); `None` for an import by ordinal.
    pub fn import_ident(&self, import: ImportName<'_>) -> Option<&'s str> {
        if import.name.is_empty() {
            return None;
        }
        self.forms(import.name).map(|f| f.ident)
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

/// The debug function the session's debug information gives for `entry`.
pub(crate) fn debug_function(debug: Option<&DebugInfo>, entry: Va) -> Option<&DebugFunction> {
    debug?.function_at(entry.0)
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

    #[test]
    fn identifiers_of_overloads_and_collisions() {
        let names = [
            "_ZN4Rect4areaEv",
            "_ZN4Rect4areaEi",
            "_ZNK4Rect4areaEv",
            "_ZN4Rect5widthEv",
            "_ZN4RectC1Eii",
            "_ZN4RectC2Eii",
            "_ZN4RectD0Ev",
            "_ZN4RectD1Ev",
            "Rect__height",
            "_ZN4Rect6heightEv",
            "stdout@GLIBC_2.2.5",
            "stdout",
            "v1",
            "local_x",
            "_ZN4core3ptr13drop_in_place17h0000000011111111E",
            "_ZN4core3ptr13drop_in_place17h0000000022222222E",
            "_ZN4core3ptr13drop_in_place17h1234567833333333E",
        ];
        let t = NameTable::of(&names, Format::Elf);
        let expect = [
            ("_ZN4Rect4areaEv", "Rect__area_void"),
            ("_ZN4Rect4areaEi", "Rect__area_int"),
            ("_ZNK4Rect4areaEv", "Rect__area_void_const"),
            // Unique: no suffix.
            ("_ZN4Rect5widthEv", "Rect__width"),
            ("_ZN4RectC1Eii", "Rect__Rect"),
            ("_ZN4RectC2Eii", "Rect__Rect_base"),
            ("_ZN4RectD0Ev", "Rect__dtor_deleting"),
            ("_ZN4RectD1Ev", "Rect__dtor"),
            // A plain name keeps itself; the C++ name it collides with is suffixed.
            ("Rect__height", "Rect__height"),
            ("_ZN4Rect6heightEv", "Rect__height_void"),
            // ELF versions of one name are one name.
            ("stdout@GLIBC_2.2.5", "stdout"),
            ("stdout", "stdout"),
            ("v1", "v1_"),
            ("local_x", "x_local_x_"),
            // Rust instances: the hash, then a number for the hashes that start alike.
            ("_ZN4core3ptr13drop_in_place17h0000000011111111E", "core__ptr__drop_in_place_h00000000"),
            ("_ZN4core3ptr13drop_in_place17h0000000022222222E", "core__ptr__drop_in_place_h00000000_2"),
            ("_ZN4core3ptr13drop_in_place17h1234567833333333E", "core__ptr__drop_in_place_h12345678"),
        ];
        for (raw, ident) in expect {
            assert_eq!(t.ident(raw), ident, "{raw}");
        }
    }

    #[test]
    fn identifiers_are_stable_and_unique() {
        let names = [
            "_ZN4Rect4areaEv",
            "_ZN4Rect4areaEi",
            "_ZN5Shape4nameEv",
            "main",
            "main.cold",
            "main_cold",
            "_Z3foov",
            "foo",
            "_Z3foov.isra.0",
        ];
        let t = NameTable::of(&names, Format::Elf);
        let idents: HashSet<&str> = names.iter().map(|n| t.ident(n)).collect();
        assert_eq!(idents.len(), names.len(), "unique: {idents:?}");
        // Input order and unrelated names do not change an identifier.
        let mut more = names.to_vec();
        more.reverse();
        more.extend(["_ZN5Other4areaEv", "unrelated", "_ZN5Shape4sizeEv"]);
        let u = NameTable::of(&more, Format::Elf);
        for n in names {
            assert_eq!(t.ident(n), u.ident(n), "{n}");
        }
        assert_eq!(t.ident("foo"), "foo");
        assert_eq!(t.ident("_Z3foov"), "foo_void");
        assert_eq!(t.ident("main_cold"), "main_cold");
        // A rewritten plain name that collides gets the hash of its raw name.
        assert_eq!(t.ident("main.cold"), format!("main_cold_h{:08x}", fd_names::fnv1a(b"main.cold")));
    }

    #[test]
    fn disambiguators() {
        let mut out = String::new();
        let mut check = |params: &str, expected: &str| {
            out.clear();
            disambiguator(params, "raw", &mut out);
            assert_eq!(out, expected, "{params}");
        };
        check("(int)", "int");
        check("()", "void");
        check("() const", "void_const");
        check("(char const*, unsigned long)", "char_const_ptr_unsigned_long");
        check("(void) const", "void_const");
        check("h0123456789abcdef", "h01234567");
        check("", &format!("h{:08x}", fd_names::fnv1a(b"raw")));
        let long = format!("({})", "std::vector<int, std::allocator<int> >, ".repeat(3));
        check(&long, &format!("h{:08x}", fd_names::fnv1a(b"raw")));
    }
}
