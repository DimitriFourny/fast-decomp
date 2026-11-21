//! The per-ABI library: every table that applies to one ABI, decoded once, with name lookup.

use std::fmt;
use std::sync::OnceLock;

use crate::abi::{Abi, Layout};
use crate::ctype::{Type, TypeId, TypeTable};
use crate::data::{Source, sources};
use crate::families::{CName, LibClass, c_name, classify, classify_version};
use crate::format::{AbiTypedefs, ArgRule, ConstantKind, Field, Item, Param, Reader, Rule, Section};
use crate::hash::StrIndex;
use crate::noreturn::rust_symbol_is;

const NONE: u32 = u32::MAX;

/// How a function is called when not by the platform's C convention.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CallConv {
    /// The C calling convention of the library's ABI.
    Default,
    /// A Swift runtime entry: argument and result registers are not the C ones. The declaration
    /// names the function and its noreturn status only.
    Swift,
}

/// The declaration of a library function.
#[derive(Clone, Copy, Debug)]
pub struct Prototype {
    /// The C name of the declaration (for an alias such as `fopen64`, the name it resolves to).
    pub name: &'static str,
    pub ret: TypeId,
    params: (u32, u32),
    pub variadic: bool,
    pub noreturn: bool,
    pub convention: CallConv,
    /// The fixed parameter that describes the variadic arguments, when one does.
    pub arg_rule: Option<ArgRule>,
    /// `alloc_size` parameters: the result is null or a fresh object of their product in bytes.
    pub alloc_size: [Option<u8>; 2],
    family: u16,
    file: u16,
    header: u32,
}

/// An imported data symbol (`stdout`, `environ`): its type, never an extent or a value.
#[derive(Clone, Copy, Debug)]
pub struct Variable {
    pub name: &'static str,
    pub ty: TypeId,
    /// The object itself is const-qualified.
    pub is_const: bool,
    family: u16,
    file: u16,
    header: u32,
}

/// The layout of a struct or union on the library's ABI.
#[derive(Clone, Copy, Debug)]
pub struct Record {
    /// `struct stat`, `union sigval`, a typedef name for a tagless record, or `outer.member` for
    /// the unnamed record type of a member.
    pub name: &'static str,
    /// Bytes; `None` for the unnamed record type of a member (its fields give its extent).
    pub size: Option<u32>,
    pub align: Option<u32>,
    pub is_union: bool,
    fields: (u32, u32),
    file: u16,
    header: u32,
}

/// A problem in the embedded data. There are none in a released build; tests assert it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DataError {
    pub file: &'static str,
    pub line: u32,
    pub message: String,
}

struct Family {
    name: &'static str,
    rule: Rule,
}

struct FileInfo {
    provenance: &'static str,
}

/// Entries that share a name, in priority order: `index` gives the first, `next` links the rest.
struct Chains {
    index: StrIndex<'static>,
    next: Vec<u32>,
}

impl Chains {
    fn with_capacity(entries: usize) -> Self {
        Chains { index: StrIndex::with_capacity(entries), next: Vec::with_capacity(entries) }
    }

    /// Links entry number `self.next.len()` (the one being added) under `name`.
    fn push(&mut self, name: &'static str) {
        let entry = self.next.len() as u32;
        self.next.push(NONE);
        let mut at = self.index.insert(name, entry);
        if at != entry {
            while let Some(&next) = self.next.get(at as usize).filter(|&&next| next != NONE) {
                at = next;
            }
            if let Some(slot) = self.next.get_mut(at as usize) {
                *slot = entry;
            }
        }
    }

    fn iter<'a>(&'a self, name: &str) -> impl Iterator<Item = u32> + 'a {
        let mut at = self.index.get(name).unwrap_or(NONE);
        std::iter::from_fn(move || {
            let current = at;
            at = *self.next.get(current as usize)?;
            Some(current)
        })
    }
}

/// Everything the data says about one ABI. Immutable once built; lookups do not allocate.
pub struct Library {
    abi: Abi,
    types: TypeTable,
    families: Vec<Family>,
    files: Vec<FileInfo>,
    headers: Vec<&'static str>,
    protos: Vec<Prototype>,
    params: Vec<Param>,
    proto_names: Chains,
    vars: Vec<Variable>,
    var_names: Chains,
    records: Vec<Record>,
    fields: Vec<Field>,
    record_names: StrIndex<'static>,
    constants: Vec<i128>,
    constant_names: StrIndex<'static>,
    constant_sets: Vec<(ConstantKind, &'static str, &'static str)>,
    constant_set_names: StrIndex<'static>,
    constant_args: Vec<&'static str>,
    constant_arg_names: StrIndex<'static>,
    /// Functions flagged noreturn that have no prototype: (name, family).
    noreturn_only: Vec<(&'static str, u16)>,
    noreturn_only_names: Chains,
    noreturn_symbols: StrIndex<'static>,
    noreturn_rust_paths: Vec<&'static str>,
    fp_env_writers: StrIndex<'static>,
    errors: Vec<DataError>,
}

static LIBRARIES: [OnceLock<Library>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];

impl Library {
    /// The library of `abi`, built from the embedded data on first use.
    pub fn for_abi(abi: Abi) -> &'static Library {
        LIBRARIES[abi.index()].get_or_init(|| Library::build(abi, sources()))
    }

    /// Decodes the tables of `sources` that apply to `abi`. Earlier sources have priority when
    /// two families declare the same name. Lines that do not decode are skipped and reported by
    /// [`Library::data_errors`].
    pub fn build(abi: Abi, sources: &[Source]) -> Library {
        let lines: usize = sources.iter().map(|source| source.text.len() / 48).sum();
        let mut library = Library {
            abi,
            types: TypeTable::new(abi),
            families: Vec::new(),
            files: Vec::new(),
            headers: Vec::new(),
            protos: Vec::with_capacity(lines),
            params: Vec::with_capacity(lines * 4),
            proto_names: Chains::with_capacity(lines),
            vars: Vec::new(),
            var_names: Chains::with_capacity(1024),
            records: Vec::new(),
            fields: Vec::new(),
            record_names: StrIndex::with_capacity(2048),
            constants: Vec::new(),
            constant_names: StrIndex::with_capacity(1024),
            constant_sets: Vec::new(),
            constant_set_names: StrIndex::with_capacity(128),
            constant_args: Vec::new(),
            constant_arg_names: StrIndex::with_capacity(256),
            noreturn_only: Vec::new(),
            noreturn_only_names: Chains::with_capacity(64),
            noreturn_symbols: StrIndex::with_capacity(64),
            noreturn_rust_paths: Vec::new(),
            fp_env_writers: StrIndex::with_capacity(32),
            errors: Vec::new(),
        };
        // ABI typedefs are used by type codes of other files, so their sections are read first.
        let mut abi_typedefs = AbiTypedefs::default();
        let empty = AbiTypedefs::default();
        for source in sources.iter().filter(|source| source.text.contains("\n!abi-typedefs ")) {
            let mut reader = Reader::new(source.text, &empty);
            let mut section = None;
            loop {
                match reader.read(&mut library.types) {
                    Ok(false) => break,
                    Ok(true) => {}
                    Err(_) => continue, // reported by the main pass
                }
                match reader.item() {
                    Some(Item::Section(Section::AbiTypedefs(abis))) => section = Some(abis),
                    Some(Item::Section(_)) => {
                        section = None;
                        reader.skip_section();
                    }
                    Some(Item::AbiTypedef { name, kinds }) => {
                        if let Some(abis) = section {
                            abi_typedefs.insert(name, abis, kinds);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut aliases = Vec::new();
        for source in sources {
            library.load(source, &abi_typedefs, &mut aliases);
        }
        // A typedef alias names the record its target (possibly another alias) resolves to.
        for _ in 0..8 {
            aliases.retain(|&(name, target)| match library.record_names.get(target) {
                Some(record) => {
                    library.record_names.insert(name, record);
                    false
                }
                None => true,
            });
        }
        library
    }

    fn family_id(&mut self, name: &'static str, rule: Rule) -> u16 {
        match self.families.iter().position(|family| family.name == name) {
            Some(index) => index as u16,
            None => {
                self.families.push(Family { name, rule });
                (self.families.len() - 1) as u16
            }
        }
    }

    fn load(
        &mut self,
        source: &Source,
        abi_typedefs: &AbiTypedefs,
        aliases: &mut Vec<(&'static str, &'static str)>,
    ) {
        let file = self.files.len() as u16;
        self.files.push(FileInfo { provenance: "" });
        let header_base = self.headers.len() as u32;
        let mut reader = Reader::new(source.text, abi_typedefs);
        let mut family = 0u16;
        let mut section = Section::Preamble;
        loop {
            match reader.read(&mut self.types) {
                Ok(false) => break,
                Ok(true) => {}
                Err(error) => {
                    self.errors.push(DataError {
                        file: source.path,
                        line: error.line,
                        message: error.message,
                    });
                    continue;
                }
            }
            let Some(item) = reader.item() else { continue };
            match item {
                Item::Meta { key: "provenance", value } => {
                    if let Some(info) = self.files.last_mut() {
                        info.provenance = value;
                    }
                }
                Item::Headers(headers) => self.headers.extend_from_slice(headers),
                Item::Section(next) => {
                    section = next;
                    let applies = match next {
                        Section::Family { name, abis, rule } => {
                            family = self.family_id(name, rule);
                            abis[self.abi.index()]
                        }
                        Section::NoReturn { family: name } => {
                            match self.families.iter().position(|known| known.name == name) {
                                Some(index) => {
                                    family = index as u16;
                                    true
                                }
                                // The family has no table on this ABI.
                                None => false,
                            }
                        }
                        Section::Records(abi) | Section::Constants(abi) => abi == self.abi,
                        // Read by the first pass.
                        Section::AbiTypedefs(_) => false,
                        Section::Preamble
                        | Section::ConstantSets
                        | Section::ConstantArgs
                        | Section::Names(_) => true,
                    };
                    if !applies {
                        reader.skip_section();
                    }
                }
                Item::Proto { name, ret, params, flags, header } => {
                    if self.proto_names.iter(name).any(|at| self.protos[at as usize].family == family) {
                        continue; // an earlier source of the same family declared it
                    }
                    let start = self.params.len() as u32;
                    self.params.extend_from_slice(params);
                    self.proto_names.push(name);
                    self.protos.push(Prototype {
                        name,
                        ret,
                        params: (start, params.len() as u32),
                        variadic: flags.variadic,
                        noreturn: flags.noreturn,
                        convention: if flags.swift { CallConv::Swift } else { CallConv::Default },
                        arg_rule: flags.rule,
                        alloc_size: flags.alloc_size,
                        family,
                        file,
                        header: header_base + header,
                    });
                }
                Item::Var { name, ty, is_const, header } => {
                    if self.var_names.iter(name).any(|at| self.vars[at as usize].family == family) {
                        continue;
                    }
                    self.var_names.push(name);
                    self.vars.push(Variable {
                        name,
                        ty,
                        is_const,
                        family,
                        file,
                        header: header_base + header,
                    });
                }
                Item::RecordAlias { name, target } => aliases.push((name, target)),
                Item::Record { name, size, align, is_union, header, fields } => {
                    let index = self.records.len() as u32;
                    if self.record_names.insert(name, index) != index {
                        continue;
                    }
                    let start = self.fields.len() as u32;
                    self.fields.extend_from_slice(fields);
                    self.records.push(Record {
                        name,
                        size: (size != 0).then_some(size),
                        align: (align != 0).then_some(align),
                        is_union,
                        fields: (start, fields.len() as u32),
                        file,
                        header: header_base + header,
                    });
                }
                Item::Constant { name, value } => {
                    let index = self.constants.len() as u32;
                    if self.constant_names.insert(name, index) == index {
                        self.constants.push(value);
                    }
                }
                Item::ConstantSet { name, kind, names, fields } => {
                    let index = self.constant_sets.len() as u32;
                    if self.constant_set_names.insert(name, index) == index {
                        self.constant_sets.push((kind, names, fields));
                    }
                }
                Item::ConstantArgs { function, args } => {
                    let index = self.constant_args.len() as u32;
                    if self.constant_arg_names.insert(function, index) == index {
                        self.constant_args.push(args);
                    }
                }
                Item::Name { name, .. } => match section {
                    Section::NoReturn { .. } => {
                        match self
                            .proto_names
                            .iter(name)
                            .find(|&at| self.protos[at as usize].family == family)
                        {
                            Some(at) => self.protos[at as usize].noreturn = true,
                            None => {
                                self.noreturn_only_names.push(name);
                                self.noreturn_only.push((name, family));
                            }
                        }
                    }
                    Section::Names("fp-env-writers") => {
                        self.fp_env_writers.insert(name, 0);
                    }
                    Section::Names("noreturn-symbols") => {
                        self.noreturn_symbols.insert(name, 0);
                    }
                    Section::Names("noreturn-rust-paths") => self.noreturn_rust_paths.push(name),
                    _ => self.errors.push(DataError {
                        file: source.path,
                        line: 0,
                        message: format!("name `{name}` in an unknown list"),
                    }),
                },
                Item::Meta { .. } | Item::Typedef { .. } | Item::AbiTypedef { .. } => {}
            }
        }
    }

    pub fn abi(&self) -> Abi {
        self.abi
    }

    pub fn types(&self) -> &TypeTable {
        &self.types
    }

    /// Lines of the embedded data that failed to decode.
    pub fn data_errors(&self) -> &[DataError] {
        &self.errors
    }

    /* ------------------------------------------------------------ lookup */

    /// The class of the library an import names, and the import's C name.
    fn identify<'a>(&self, import_name: &'a str, library: Option<&'a str>) -> (CName<'a>, LibClass<'a>) {
        let name = c_name(self.abi, import_name);
        let class = match (library, name.version) {
            (Some(library), _) => classify(self.abi, library, |stem| {
                self.families
                    .iter()
                    .any(|family| family.rule == Rule::Dll && family.name.eq_ignore_ascii_case(stem))
            }),
            (None, Some(version)) => classify_version(version),
            (None, None) => LibClass::Any,
        };
        (name, class)
    }

    /// The first entry named `name` whose family `class` accepts. `libc_only` restricts the
    /// choice to C library families (for aliases that only the C library defines).
    fn select(
        &self,
        chains: &Chains,
        family_of: impl Fn(u32) -> u16,
        name: &str,
        class: LibClass<'_>,
        libc_only: bool,
    ) -> Option<u32> {
        let family = |at: u32| self.families.get(family_of(at) as usize);
        let rule_ok = |rule: Rule| !libc_only || rule == Rule::Libc;
        match class {
            LibClass::Unknown => None,
            LibClass::Any => {
                chains.iter(name).find(|&at| family(at).is_some_and(|family| rule_ok(family.rule)))
            }
            LibClass::Rule(rule) => chains
                .iter(name)
                .find(|&at| family(at).is_some_and(|family| family.rule == rule && rule_ok(rule))),
            LibClass::WinSystem { stem, crt } => {
                let own = |family: &Family| match family.rule {
                    Rule::Libc => crt,
                    Rule::Dll => !crt && family.name.eq_ignore_ascii_case(stem),
                    _ => false,
                };
                let windows =
                    |family: &Family| matches!(family.rule, Rule::Libc | Rule::Dll) && rule_ok(family.rule);
                chains
                    .iter(name)
                    .find(|&at| family(at).is_some_and(|family| own(family) && rule_ok(family.rule)))
                    .or_else(|| chains.iter(name).find(|&at| family(at).is_some_and(windows)))
            }
        }
    }

    /// `select` on the name, then on the names the platform's C library treats as the same
    /// function: the Windows CRT's POSIX names with and without the leading underscore, glibc's
    /// `__isoc99_` / `__isoc23_` redirections and its `*64` large-file names (identical on LP64).
    fn select_with_aliases(
        &self,
        chains: &Chains,
        family_of: impl Fn(u32) -> u16 + Copy,
        name: &str,
        class: LibClass<'_>,
    ) -> Option<u32> {
        if let Some(found) = self.select(chains, family_of, name, class, false) {
            return Some(found);
        }
        let alias = |alias: &str| self.select(chains, family_of, alias, class, true);
        match self.abi {
            Abi::Win64 => match name.strip_prefix('_') {
                Some(plain) if !plain.starts_with('_') => alias(plain),
                Some(_) => None,
                None => {
                    let mut buffer = [0u8; 96];
                    let bytes = name.as_bytes();
                    let underscored = buffer.get_mut(..bytes.len() + 1)?;
                    underscored[0] = b'_';
                    underscored[1..].copy_from_slice(bytes);
                    alias(std::str::from_utf8(underscored).ok()?)
                }
            },
            Abi::SysV => name
                .strip_prefix("__isoc99_")
                .or_else(|| name.strip_prefix("__isoc23_"))
                .or_else(|| name.strip_suffix("64"))
                .and_then(alias),
            Abi::DarwinArm64 => None,
        }
    }

    /// The prototype of an imported function. `import_name` is the name as the image's import or
    /// symbol table spells it (`__imp_CreateFileW`, `memcpy@GLIBC_2.14`, `_fopen$UNIX2003`);
    /// `library` is the DLL name, soname or install path the import is bound to, when the
    /// container says. An import bound to a library the data does not know has no prototype.
    pub fn lookup(&self, import_name: &str, library: Option<&str>) -> Option<&Prototype> {
        let (name, class) = self.identify(import_name, library);
        let family_of = |at: u32| self.protos.get(at as usize).map_or(u16::MAX, |proto| proto.family);
        let at = self.select_with_aliases(&self.proto_names, family_of, name.name, class)?;
        self.protos.get(at as usize)
    }

    /// The prototype declared under exactly the C name `name`, in family priority order: name
    /// evidence only, for symbols that are not imports.
    pub fn lookup_c_name(&self, name: &str) -> Option<&Prototype> {
        self.protos.get(self.proto_names.index.get(name)? as usize)
    }

    /// The imported data symbol `import_name` (`stdout`, `environ`, `__stdoutp`), under the
    /// identity rules of [`Library::lookup`].
    pub fn variable(&self, import_name: &str, library: Option<&str>) -> Option<&Variable> {
        let (name, class) = self.identify(import_name, library);
        let family_of = |at: u32| self.vars.get(at as usize).map_or(u16::MAX, |var| var.family);
        let at = self.select(&self.var_names, family_of, name.name, class, false)?;
        self.vars.get(at as usize)
    }

    /// Every prototype of this ABI, in source order.
    pub fn prototypes(&self) -> &[Prototype] {
        &self.protos
    }

    pub fn variables(&self) -> &[Variable] {
        &self.vars
    }

    pub fn params(&self, prototype: &Prototype) -> &[Param] {
        let (start, len) = prototype.params;
        self.params.get(start as usize..(start + len) as usize).unwrap_or(&[])
    }

    /// The family the declaration belongs to (`kernel32`, `crt`, `glibc`, `posix`...).
    pub fn family(&self, prototype: &Prototype) -> &'static str {
        self.families.get(prototype.family as usize).map_or("", |family| family.name)
    }

    /// The header (or cited source) that declares the function.
    pub fn header(&self, prototype: &Prototype) -> &'static str {
        self.headers.get(prototype.header as usize).copied().unwrap_or("")
    }

    /// The provenance line of the table the declaration came from.
    pub fn provenance(&self, prototype: &Prototype) -> &'static str {
        self.files.get(prototype.file as usize).map_or("", |file| file.provenance)
    }

    pub fn variable_header(&self, variable: &Variable) -> &'static str {
        self.headers.get(variable.header as usize).copied().unwrap_or("")
    }

    pub fn variable_family(&self, variable: &Variable) -> &'static str {
        self.families.get(variable.family as usize).map_or("", |family| family.name)
    }

    pub fn variable_provenance(&self, variable: &Variable) -> &'static str {
        self.files.get(variable.file as usize).map_or("", |file| file.provenance)
    }

    /// The prototype as a C declaration: `HANDLE CreateFileW(LPCWSTR lpFileName, ...)`.
    pub fn declaration<'a>(&'a self, prototype: &'a Prototype) -> Declaration<'a> {
        Declaration { library: self, prototype }
    }

    /* ----------------------------------------------------------- records */

    /// The layout of the record `name` (`struct stat`) or of the record a typedef names (`FILE`).
    pub fn record(&self, name: &str) -> Option<&Record> {
        let index = self.record_names.get(name).or_else(|| {
            // The macOS SDK spells POSIX types in prototypes as `__darwin_pthread_mutex_t`.
            self.record_names.get(name.strip_prefix("__darwin_")?)
        })?;
        self.records.get(index as usize)
    }

    /// The record a type denotes, through typedef names.
    pub fn record_of(&self, ty: TypeId) -> Option<&Record> {
        let mut ty = ty;
        for _ in 0..64 {
            match self.types.get(ty) {
                Type::Record(name) => return self.record(self.types.name(name)),
                Type::Typedef { name, to } => match self.record(self.types.name(name)) {
                    Some(record) => return Some(record),
                    None => ty = to,
                },
                _ => return None,
            }
        }
        None
    }

    pub fn records(&self) -> &[Record] {
        &self.records
    }

    pub fn fields(&self, record: &Record) -> &[Field] {
        let (start, len) = record.fields;
        self.fields.get(start as usize..(start + len) as usize).unwrap_or(&[])
    }

    pub fn record_header(&self, record: &Record) -> &'static str {
        self.headers.get(record.header as usize).copied().unwrap_or("")
    }

    pub fn record_provenance(&self, record: &Record) -> &'static str {
        self.files.get(record.file as usize).map_or("", |file| file.provenance)
    }

    /// Size and alignment of a type on this ABI; `None` when it involves a record without a
    /// known layout or an array of unknown extent.
    pub fn layout(&self, ty: TypeId) -> Option<Layout> {
        self.types.layout(ty, &|name| {
            let record = self.record(name)?;
            Some(Layout { size: u64::from(record.size?), align: record.align? })
        })
    }

    /* ---------------------------------------------------------- noreturn */

    /// Whether the imported function never returns: its prototype says so, or the data lists it
    /// as noreturn for its family. Same identity rules as [`Library::lookup`].
    pub fn is_noreturn(&self, import_name: &str, library: Option<&str>) -> bool {
        let (name, class) = self.identify(import_name, library);
        let proto_family = |at: u32| self.protos.get(at as usize).map_or(u16::MAX, |proto| proto.family);
        if let Some(at) = self.select_with_aliases(&self.proto_names, proto_family, name.name, class) {
            return self.protos.get(at as usize).is_some_and(|proto| proto.noreturn);
        }
        let only_family = |at: u32| self.noreturn_only.get(at as usize).map_or(u16::MAX, |entry| entry.1);
        self.select(&self.noreturn_only_names, only_family, name.name, class, false).is_some()
    }

    /// Whether a function symbol (not an import: a local or statically linked function that kept
    /// its name) is known never to return. Name evidence only: a C name some table of this ABI
    /// declares noreturn, a listed runtime symbol (Go), or the Rust mangling of a panic path.
    pub fn is_noreturn_symbol(&self, symbol: &str) -> bool {
        let name = c_name(self.abi, symbol).name;
        self.proto_names.iter(name).any(|at| self.protos.get(at as usize).is_some_and(|proto| proto.noreturn))
            || self.noreturn_only_names.index.get(name).is_some()
            || self.noreturn_symbols.get(symbol).is_some()
            || (["_R", "_ZN", "__R", "__ZN"].iter().any(|prefix| symbol.starts_with(prefix))
                && self.noreturn_rust_paths.iter().any(|path| rust_symbol_is(symbol, path)))
    }

    /// Whether the function (by import name) changes the floating-point control state
    /// (`fesetround`, `_controlfp`...): a call to it invalidates the default-environment premise.
    pub fn is_fp_env_writer(&self, import_name: &str) -> bool {
        self.fp_env_writers.get(c_name(self.abi, import_name).name).is_some()
    }

    /* --------------------------------------------------------- constants */

    pub(crate) fn constant_set_data(
        &self,
        function: &str,
        param: usize,
    ) -> Option<(ConstantKind, &'static str, &'static str)> {
        let args = self.constant_args.get(self.constant_arg_names.get(function)? as usize)?;
        let set = args.split(',').find_map(|arg| {
            let (index, set) = arg.split_once(':')?;
            (index.parse::<usize>().ok()? == param).then_some(set)
        })?;
        self.constant_sets.get(self.constant_set_names.get(set)? as usize).copied()
    }

    /// The value of the named constant in this ABI's headers (`O_CREAT`, `MEM_COMMIT`).
    pub fn constant(&self, name: &str) -> Option<i128> {
        self.constants.get(self.constant_names.get(name)? as usize).copied()
    }
}

/// Prints a prototype as a C declaration; see [`Library::declaration`].
pub struct Declaration<'a> {
    library: &'a Library,
    prototype: &'a Prototype,
}

impl fmt::Display for Declaration<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let types = &self.library.types;
        let params = self.library.params(self.prototype);
        let mut list = String::new();
        for (index, param) in params.iter().enumerate() {
            if index > 0 {
                list.push_str(", ");
            }
            list.push_str(&types.display_named(param.ty, param.name).to_string());
        }
        if self.prototype.variadic {
            list.push_str(if params.is_empty() { "..." } else { ", ..." });
        } else if params.is_empty() {
            list.push_str("void");
        }
        let declarator = format!("{}({list})", self.prototype.name);
        write!(f, "{}", types.display_named(self.prototype.ret, &declarator))
    }
}
