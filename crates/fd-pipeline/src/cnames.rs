//! The emitter's name resolver (`fd_emit::Names`) on top of the pipeline's [`Names`]: every
//! name it returns is a C identifier that cannot be mistaken for a name the emitter generates.
//!
//! Spelling of a symbol, import or function name (`docs/PIPELINE.md`, "C names"):
//!
//! 1. no name, a `sub_<hex>` function, an import by ordinal only: `None` (the emitter prints
//!    its own `sub_<hex>` / `&g_<hex>` form);
//! 2. a C identifier that is not reserved: the name itself (C++ mangled names are identifiers);
//! 3. anything else is *rewritten*: every character outside `[A-Za-z0-9_]` becomes `_`
//!    (`foo.cold` → `foo_cold`, `memcpy@plt` → `memcpy_plt`), a leading digit gets a `_`
//!    in front, a reserved result gets a trailing `_` (`v1` → `v1_`, `rdi` → `rdi_`); when the
//!    result is the name of another symbol of the image or of an earlier rewrite (raw names in
//!    byte order), `_2`, `_3`, … is appended.
//!
//! Reserved: C keywords and the type names of the dialect; the names of the emitter's locals,
//! inputs and frame objects (`v<n>`, `a<n>`, registers, `local_*`, `stack_arg_*`, `shadow_*`,
//! `ret_addr`), its address forms (`sub_<hex>`, `g_<hex>`); the markers and helpers of
//! `fd_prelude.h` (see [`is_reserved`]).
//!
//! Rewrites are computed once per session ([`Spellings::new`]); a lookup of a name that needs
//! none costs one scan of its bytes.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt::Write as _;

use fd_core::Va;
use fd_discover::Program;
use fd_image::{Bytes, Image, SectionKind, SymbolKind};
use fd_ir::{Function, Op};
use iced_x86::{Decoder, DecoderOptions, Formatter, IntelFormatter};

use crate::data::DataCtx;
use crate::names::{FuncName, Names};

/// The rewritten spellings of the names that need one (rule 3), sorted by raw name.
#[derive(Debug, Default)]
pub(crate) struct Spellings {
    rewrites: Vec<(Box<str>, Box<str>)>,
}

impl Spellings {
    /// Collects every name the resolver can return (function, import and data symbol names)
    /// and spells the ones that are not usable as they are.
    pub(crate) fn new(image: &Image, program: &Program) -> Spellings {
        let functions = program.functions().filter_map(|f| f.name());
        let imports = image.imports().map(|import| import.name);
        let data = image.symbols().filter(|s| s.kind == SymbolKind::Object).map(|s| s.name);
        Spellings::of(functions.chain(imports).chain(data))
    }

    /// The spellings for this set of raw names (any order, repeats allowed).
    fn of<'a>(names: impl Iterator<Item = &'a str> + Clone) -> Spellings {
        let all = names.filter(|name| !name.is_empty());
        let mut raw: Vec<&str> = all.clone().filter(|name| !usable(name)).collect();
        if raw.is_empty() {
            return Spellings::default();
        }
        raw.sort_unstable();
        raw.dedup();
        let taken: HashSet<&str> = all.filter(|name| usable(name)).collect();
        let mut rewrites: Vec<(Box<str>, Box<str>)> = Vec::with_capacity(raw.len());
        let mut base = String::new();
        let mut spelling = String::new();
        let mut assigned: HashSet<Box<str>> = HashSet::with_capacity(raw.len());
        for name in raw {
            base.clear();
            if name.starts_with(|c: char| c.is_ascii_digit()) {
                base.push('_');
            }
            base.extend(name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }));
            if is_reserved(&base) {
                base.push('_');
            }
            spelling.clone_from(&base);
            let mut n = 2u32;
            while taken.contains(spelling.as_str()) || assigned.contains(spelling.as_str()) {
                spelling.clear();
                let _ = write!(spelling, "{base}_{n}");
                n += 1;
            }
            assigned.insert(Box::from(spelling.as_str()));
            rewrites.push((Box::from(name), Box::from(spelling.as_str())));
        }
        Spellings { rewrites }
    }

    /// The C spelling of a raw name (rules 2 and 3).
    pub(crate) fn spell<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        if name.is_empty() {
            return None;
        }
        if usable(name) {
            return Some(name);
        }
        let index = self.rewrites.binary_search_by(|(raw, _)| (**raw).cmp(name)).ok()?;
        self.rewrites.get(index).map(|(_, spelling)| &**spelling)
    }
}

/// A C identifier that is not reserved.
fn usable(name: &str) -> bool {
    is_identifier(name) && !is_reserved(name)
}

fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|first| first == b'_' || first.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

/// Whether `name` (an identifier) could be read as something the emitter or the prelude
/// defines: a keyword or type, a local, input or frame object name, an address form, a marker,
/// a helper.
fn is_reserved(name: &str) -> bool {
    const WORDS: &[&str] = &[
        // C17 keywords and what <stdbool.h>, <stdint.h> and the prelude add.
        "auto",
        "break",
        "case",
        "char",
        "const",
        "continue",
        "default",
        "do",
        "double",
        "else",
        "enum",
        "extern",
        "float",
        "for",
        "goto",
        "if",
        "inline",
        "int",
        "long",
        "register",
        "restrict",
        "return",
        "short",
        "signed",
        "sizeof",
        "static",
        "struct",
        "switch",
        "typedef",
        "union",
        "unsigned",
        "void",
        "volatile",
        "while",
        "bool",
        "true",
        "false",
        "NULL",
        "int8_t",
        "int16_t",
        "int32_t",
        "int64_t",
        "int128_t",
        "uint8_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "uint128_t",
        "v128_t",
        "v256_t",
        "v512_t",
        "fn_t",
        "INT8_MIN",
        "INT16_MIN",
        "INT32_MIN",
        "INT64_MIN",
        "INT8_MAX",
        "INT16_MAX",
        "INT32_MAX",
        "INT64_MAX",
        "UINT8_MAX",
        "UINT16_MAX",
        "UINT32_MAX",
        "UINT64_MAX",
        // Frame objects, markers and helpers of the emitter and the prelude.
        "ret_addr",
        "sext",
        "u128",
        "insert128",
        "store_w",
        "as_f32",
        "as_f64",
        "as_u32",
        "as_u64",
        "__unknown",
        "__indirect_jump",
        "__trap",
        "__unreachable",
        "__regs",
        "__regs_t",
        "__tailcall",
    ];
    /// Helper families of the prelude: `<stem><width>` and `<stem>_w`.
    const FAMILIES: &[&str] = &[
        "shl",
        "lshr",
        "ashr",
        "rol",
        "ror",
        "umin",
        "umax",
        "smin",
        "smax",
        "addsat_u",
        "subsat_u",
        "addsat_s",
        "subsat_s",
        "truncsat_u",
        "truncsat_s",
        "truncsat_su",
        "clz",
        "ctz",
        "popcnt",
        "bswap",
        "parity",
        "mulhi_u",
        "mulhi_s",
        "add_carry_u",
        "adc_carry_u",
        "sub_borrow_u",
        "sbb_borrow_u",
        "add_overflow_s",
        "adc_overflow_s",
        "sub_overflow_s",
        "sbb_overflow_s",
    ];
    const PREFIXES: &[&str] = &[
        "local_",
        "stack_arg_",
        "shadow_",
        "__undef",
        "__clobbered_",
        "__fd_",
        "vtable_",
        "fd_",
        "FD_",
        "v_",
        "f32_",
        "f64_",
    ];
    let numbered = |prefix: &str, digits: fn(u8) -> bool| {
        name.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty() && rest.bytes().all(digits))
    };
    let decimal = |b: u8| b.is_ascii_digit();
    let hex = |b: u8| b.is_ascii_hexdigit();
    WORDS.contains(&name)
        || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || numbered("v", decimal)
        || numbered("a", decimal)
        || numbered("sub_", hex)
        || numbered("g_", hex)
        || FAMILIES.iter().any(|stem| numbered(stem, decimal) || name.strip_prefix(stem) == Some("_w"))
        || fd_x86::ISA.regs.iter().any(|reg| reg.name == name)
}

thread_local! {
    /// One formatter per thread, made on first use (`IntelFormatter` is not `Send`, so a
    /// worker cannot own one; pool threads live for the whole run).
    static FORMATTER: RefCell<Option<IntelFormatter>> = const { RefCell::new(None) };
}

/// The mnemonics of the unknown effects of one function, formatted by iced (prefixes included:
/// `rep stosb`). Owned by a worker and refilled per function.
#[derive(Debug, Default)]
pub(crate) struct Mnemonics {
    text: String,
    /// Sorted by address: (address, start, end) in `text`.
    sites: Vec<(Va, u32, u32)>,
}

impl Mnemonics {
    pub(crate) fn fill(&mut self, func: &Function, image: &Image) {
        self.text.clear();
        self.sites.clear();
        let mut instruction = iced_x86::Instruction::default();
        for block in func.blocks() {
            for inst in func.block_insts(block) {
                if func.op(inst) != Op::Unknown {
                    continue;
                }
                let va = func.inst_va(inst);
                let bytes = match image.bytes_at(va.0, 15) {
                    Bytes::Mapped(bytes) => bytes,
                    _ => match image.bytes_from(va.0) {
                        Some(bytes) => &bytes[..bytes.len().min(15)],
                        None => continue,
                    },
                };
                let mut decoder = Decoder::with_ip(64, bytes, va.0, DecoderOptions::NONE);
                if !decoder.can_decode() {
                    continue;
                }
                decoder.decode_out(&mut instruction);
                if instruction.is_invalid() {
                    continue;
                }
                let start = self.text.len() as u32;
                FORMATTER.with(|formatter| {
                    let mut formatter = formatter.borrow_mut();
                    formatter
                        .get_or_insert_with(IntelFormatter::new)
                        .format_mnemonic(&instruction, &mut self.text);
                });
                self.sites.push((va, start, self.text.len() as u32));
            }
        }
        self.sites.sort_unstable_by_key(|&(va, ..)| va);
    }

    fn get(&self, va: Va) -> Option<&str> {
        let index = self.sites.binary_search_by_key(&va, |&(site, ..)| site).ok()?;
        let &(_, start, end) = self.sites.get(index)?;
        self.text.get(start as usize..end as usize)
    }
}

/// `fd_emit::Names` for one function.
pub(crate) struct EmitNames<'a> {
    pub names: Names<'a>,
    pub image: &'a Image,
    pub program: &'a Program,
    pub spellings: &'a Spellings,
    pub mnemonics: &'a Mnemonics,
    pub data: DataCtx<'a>,
    /// The addresses the function uses (`fd_data::scan_function`), by address.
    pub uses: &'a [fd_data::Use],
}

impl fd_emit::Names for EmitNames<'_> {
    fn function_name(&self, va: Va) -> Option<&str> {
        match self.names.function_at(va)? {
            FuncName::Symbol(name) => self.spellings.spell(name),
            FuncName::Import(import) => self.spellings.spell(import.name),
            FuncName::Sub(_) => None,
        }
    }

    fn import_name(&self, va: Va) -> Option<&str> {
        let name = match self.names.import_slot(va) {
            Some(import) => import.name,
            None => self.image.import_by_stub(va.0)?.name,
        };
        self.spellings.spell(name)
    }

    fn import_at(&self, site: Va) -> Option<&str> {
        self.spellings.spell(self.names.import_at(site)?.name)
    }

    /// The data symbol at `va`, else the name of the vtable whose address point it is.
    fn data_name(&self, va: Va) -> Option<&str> {
        match self.names.data(va) {
            Some(name) => self.spellings.spell(name),
            None => self.data.statics.vtable_name(va.0),
        }
    }

    fn string_literal(&self, va: Va) -> Option<&[u8]> {
        // The data index's runs, in read-only data sections only: bytes of code that happen to
        // look like text are not a string.
        if self.program.function_at(va).is_some() {
            return None;
        }
        let view = self.data.view;
        if let Some(text) = self.data.statics.string_literal(view, va.0) {
            return Some(text);
        }
        // A shorter string that this function uses as an address (`fd_data::scan`'s evidence).
        if self.uses.binary_search_by_key(&va.0, |u| u.va).is_err() {
            return None;
        }
        match fd_data::index::string_at(view, va.0) {
            Some((len, fd_data::Encoding::Utf8)) if fd_data::index::read_only_data(view, va.0) => {
                view.bytes_from(va.0).get(..len as usize)
            }
            _ => None,
        }
    }

    /// The target of a thunk that is a plain `jmp` (DISCOVERY.md, *Roles*).
    fn forwards_to(&self, va: Va) -> Option<Va> {
        match self.program.function_at(va).map(|f| self.program.function(f).thunk()) {
            Some(Some(fd_discover::Thunk::Jump { target })) => Some(target),
            _ => None,
        }
    }

    /// A UTF-16LE string of the data index that this function uses as an address, in read-only
    /// data (the emitter prints `u"..."`).
    fn wide_literal(&self, va: Va) -> Option<&[u8]> {
        if self.program.function_at(va).is_some() || self.uses.binary_search_by_key(&va.0, |u| u.va).is_err()
        {
            return None;
        }
        let view = self.data.view;
        match fd_data::index::string_at(view, va.0) {
            Some((len, fd_data::Encoding::Utf16)) if fd_data::index::read_only_data(view, va.0) => {
                view.bytes_from(va.0).get(..len as usize)
            }
            _ => None,
        }
    }

    /// `Code` for a function entry; `Data` for an address in a data section that this function
    /// uses as an address (`fd_data::scan`: an access, or a value its instruction materialises as
    /// an address), except inside a named object (the emitter has no `name + offset` form).
    fn address_kind(&self, va: Va) -> fd_emit::AddressKind {
        if self.program.function_at(va).is_some() {
            return fd_emit::AddressKind::Code;
        }
        if self.uses.binary_search_by_key(&va.0, |u| u.va).is_err() {
            return fd_emit::AddressKind::Unknown;
        }
        let view = self.data.view;
        let data = view.section_at(va.0).is_some_and(|s| {
            matches!(s.kind, SectionKind::ReadOnlyData | SectionKind::Data | SectionKind::Bss)
        });
        let inside_named = view.symbol_containing(va.0).is_some_and(|s| s.va != va.0);
        if data && !inside_named { fd_emit::AddressKind::Data } else { fd_emit::AddressKind::Unknown }
    }

    /// A constant address the code loads from or stores to: the same answer as
    /// [`address_kind`](Self::address_kind), whose evidence (the function's uses) includes every
    /// such access, so that the emitter's `&g_<hex>` names exactly the globals of the index (and
    /// of `globals.h`).
    fn accessed_address(&self, va: Va) -> fd_emit::AddressKind {
        self.address_kind(va)
    }

    fn mnemonic(&self, va: Va) -> Option<&str> {
        self.mnemonics.get(va)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_are_identifiers_and_distinct() {
        let names = ["foo.cold", "foo_cold", "v1", "memcpy@plt", "3d", "main", "x.y", "x@y", "", "caf\u{e9}"];
        let spellings = Spellings::of(names.iter().copied());
        let spell = |name| spellings.spell(name);
        assert_eq!(spell("main"), Some("main"));
        assert_eq!(spell("foo_cold"), Some("foo_cold"));
        assert_eq!(spell("foo.cold"), Some("foo_cold_2"), "an existing name is not reused");
        assert_eq!(spell("v1"), Some("v1_"));
        assert_eq!(spell("memcpy@plt"), Some("memcpy_plt"));
        assert_eq!(spell("3d"), Some("_3d"));
        assert_eq!(spell("x.y"), Some("x_y"));
        assert_eq!(spell("x@y"), Some("x_y_2"), "nor an earlier rewrite (raw names in byte order)");
        assert_eq!(spell("caf\u{e9}"), Some("caf_"));
        assert_eq!(spell(""), None);
        assert_eq!(spell("not.collected"), None, "only names of the image are rewritten");
        // Deterministic: the order of the input does not matter.
        let reversed = Spellings::of(names.iter().rev().copied());
        for name in names {
            assert_eq!(reversed.spell(name), spell(name));
        }
    }

    #[test]
    fn identifiers_and_reserved_names() {
        for name in
            ["main", "_ZN4core3fmt5write17h", "__libc_start_main", "sqlite3_open", "value", "subtract"]
        {
            assert!(usable(name), "{name}");
        }
        for name in [
            "foo.cold",
            "memcpy@plt",
            "3d",
            "",
            "v1",
            "a12",
            "rdi",
            "xmm0",
            "local_18",
            "stack_arg_8",
            "ret_addr",
            "sub_401000",
            "g_14000a0c0",
            "int",
            "uint64_t",
            "shl32",
            "clz_w",
            "parity8",
            "sext",
            "__undef64",
            "__clobbered_rax",
            "__trap",
            "v_add32x4",
            "f64_to_i32_trunc",
        ] {
            assert!(!usable(name), "{name}");
        }
        // Not the emitter's forms: no digits, or not hex.
        for name in ["v", "a1b", "sub_main", "g_xyz", "shl", "shlx"] {
            assert!(usable(name), "{name}");
        }
    }
}
