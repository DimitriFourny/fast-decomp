//! The tables an [`Image`](crate::Image) is made of and the builder the three loaders fill.
//!
//! Rows are plain data. A name is a `(offset, length)` reference into the file (or, for the few
//! names that do not exist as one byte range of the file, into a small arena), so building a table
//! never allocates per entry.

use crate::map::AddrMap;
use crate::read;
use crate::types::*;

/// Sentinel for "no address" in row fields. Not 0: address 0 exists in images linked at base 0.
pub(crate) const NO_ADDR: u64 = u64::MAX;
pub(crate) const NO_INDEX: u32 = u32::MAX;

/// Most distinct warnings kept per image. Repeats of a warning only count.
const MAX_WARNINGS: usize = 64;

/// A string reference: `len` bytes at `off` in the file, or in the arena when the top bit of `len`
/// is set.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Name {
    off: u32,
    len: u32,
}

const ARENA_BIT: u32 = 1 << 31;

impl Name {
    pub(crate) const EMPTY: Name = Name { off: 0, len: 0 };

    pub(crate) fn is_empty(self) -> bool {
        self.len & !ARENA_BIT == 0
    }
}

pub(crate) struct SectionRow {
    pub name: Name,
    pub segment: Name,
    pub va: u64,
    pub size: u64,
    pub file_off: u64,
    pub file_size: u64,
    pub flags: u64,
    pub kind: SectionKind,
    pub perm: Perm,
    /// False for a section that occupies no address space of its own (ELF `.tbss`).
    pub addressable: bool,
}

pub(crate) struct SymbolRow {
    pub va: u64,
    pub size: u64,
    pub name: Name,
    pub kind: SymbolKind,
    pub binding: Binding,
    pub source: SymbolSource,
}

pub(crate) const IMPORT_WEAK: u8 = 1;
pub(crate) const IMPORT_DELAY: u8 = 2;
pub(crate) const IMPORT_COPY: u8 = 4;

pub(crate) struct ImportRow {
    pub library: Name,
    pub name: Name,
    pub version: Name,
    pub slot: u64,
    pub stub: u64,
    pub defined_at: u64,
    pub addend: i64,
    pub ordinal: u32,
    pub flags: u8,
}

impl ImportRow {
    pub(crate) fn new(library: Name, name: Name, slot: u64) -> ImportRow {
        ImportRow {
            library,
            name,
            version: Name::EMPTY,
            slot,
            stub: NO_ADDR,
            defined_at: NO_ADDR,
            addend: 0,
            ordinal: NO_INDEX,
            flags: 0,
        }
    }
}

pub(crate) struct ExportRow {
    pub name: Name,
    pub forwarder: Option<Name>,
    pub va: u64,
    pub ordinal: u32,
    pub kind: SymbolKind,
}

#[derive(Default)]
pub(crate) struct DebugRows {
    pub codeview: Option<(Name, [u8; 16], u32)>,
    /// File range of the build id.
    pub build_id: Option<(u64, u64)>,
    pub debuglink: Option<(Name, u32)>,
    pub has_dwarf: bool,
    pub uuid: Option<[u8; 16]>,
}

/// Everything an image knows besides its bytes.
pub(crate) struct Tables {
    pub format: Format,
    pub arch: Arch,
    pub abi: Abi,
    pub image_base: u64,
    pub map: AddrMap,
    pub entries: Vec<EntryPoint>,
    pub sections: Vec<SectionRow>,
    /// Indices of the address-bearing sections, sorted by address.
    pub sections_by_va: Vec<u32>,
    pub symbols: Vec<SymbolRow>,
    pub tls_symbols: Vec<SymbolRow>,
    pub libraries: Vec<Name>,
    pub imports: Vec<ImportRow>,
    /// `(slot, import index)` sorted by slot, one entry per slot.
    pub import_slots: Vec<(u64, u32)>,
    /// `(stub, import index)` sorted by stub.
    pub import_stubs: Vec<(u64, u32)>,
    pub exports: Vec<ExportRow>,
    pub pointer_slots: Vec<PointerSlot>,
    pub ifunc_slots: Vec<PointerSlot>,
    pub hints: Vec<FuncHint>,
    pub unwind: Vec<UnwindInfo>,
    pub data_ranges: Vec<DataRange>,
    pub debug: DebugRows,
    pub tls: Option<Tls>,
    pub security_cookie: Option<u64>,
    pub arena: String,
    pub warnings: Vec<LoadWarning>,
}

impl Tables {
    fn new(format: Format, arch: Arch, abi: Abi) -> Tables {
        Tables {
            format,
            arch,
            abi,
            image_base: 0,
            map: AddrMap::default(),
            entries: Vec::new(),
            sections: Vec::new(),
            sections_by_va: Vec::new(),
            symbols: Vec::new(),
            tls_symbols: Vec::new(),
            libraries: Vec::new(),
            imports: Vec::new(),
            import_slots: Vec::new(),
            import_stubs: Vec::new(),
            exports: Vec::new(),
            pointer_slots: Vec::new(),
            ifunc_slots: Vec::new(),
            hints: Vec::new(),
            unwind: Vec::new(),
            data_ranges: Vec::new(),
            debug: DebugRows::default(),
            tls: None,
            security_cookie: None,
            arena: String::new(),
            warnings: Vec::new(),
        }
    }

    /// Bytes of a name, given the whole file.
    pub(crate) fn name_bytes<'a>(&'a self, file: &'a [u8], name: Name) -> &'a [u8] {
        let (off, len) = (name.off as usize, (name.len & !ARENA_BIT) as usize);
        let source = if name.len & ARENA_BIT != 0 { self.arena.as_bytes() } else { file };
        source.get(off..off + len).unwrap_or(&[])
    }

    /// A name as text. A name that is not UTF-8 is cut at its first invalid byte.
    pub(crate) fn name<'a>(&'a self, file: &'a [u8], name: Name) -> &'a str {
        let bytes = self.name_bytes(file, name);
        match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => bytes.get(..e.valid_up_to()).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or(""),
        }
    }

    pub(crate) fn import_index_by_slot(&self, slot: u64) -> Option<u32> {
        let i = self.import_slots.binary_search_by_key(&slot, |&(s, _)| s).ok()?;
        self.import_slots.get(i).map(|&(_, index)| index)
    }

    pub(crate) fn pointer_slot(&self, slot: u64) -> Option<u64> {
        let i = self.pointer_slots.binary_search_by_key(&slot, |p| p.slot).ok()?;
        self.pointer_slots.get(i).map(|p| p.target)
    }
}

/// Loader-side view: the file bytes plus the tables being filled.
pub(crate) struct Builder<'d> {
    /// The whole file. The Mach-O loader parses a slice of it but stores whole-file offsets.
    pub data: &'d [u8],
    pub t: Tables,
    /// Bytes of string scanning still allowed, see [`Builder::cstr_in`].
    scan_budget: u64,
}

impl<'d> Builder<'d> {
    pub(crate) fn new(data: &'d [u8], format: Format, arch: Arch, abi: Abi) -> Builder<'d> {
        // Strings of a well-formed file are disjoint, so scanning them all costs at most the file
        // size. The budget only stops a hostile table whose entries all name one huge
        // unterminated region.
        let scan_budget = (data.len() as u64).saturating_mul(4).saturating_add(1 << 16);
        Builder { data, t: Tables::new(format, arch, abi), scan_budget }
    }

    /// Records a skipped piece of the file. Repeats of the same warning are counted, not stored.
    pub(crate) fn warn(&mut self, table: Table, what: &'static str, at: u64) {
        if let Some(w) = self.t.warnings.iter_mut().find(|w| w.table == table && w.what == what) {
            w.count = w.count.saturating_add(1);
        } else if self.t.warnings.len() < MAX_WARNINGS {
            self.t.warnings.push(LoadWarning { table, what, at, count: 1 });
        }
    }

    pub(crate) fn set_mappings(&mut self, raw: Vec<Mapping>) {
        let (map, repairs) = AddrMap::build(raw);
        self.t.map = map;
        for _ in 0..repairs.invalid.min(1) {
            self.warn(Table::Mappings, "empty or address-wrapping mapping dropped", 0);
        }
        if repairs.overlapping > 0 {
            self.warn(Table::Mappings, "overlapping mappings clipped", repairs.first_overlap);
        }
    }

    // ---- names -------------------------------------------------------------------------------

    fn name_ref(&mut self, off: u64, bytes: &[u8]) -> Name {
        let len = bytes.len();
        if len == 0 {
            return Name::EMPTY;
        }
        match (u32::try_from(off), u32::try_from(len)) {
            (Ok(off), Ok(len)) if len < ARENA_BIT => Name { off, len },
            // Past 4 GiB the reference does not fit; keep a copy instead.
            _ => self.arena_name(&String::from_utf8_lossy(bytes)),
        }
    }

    /// Stores a name that is not one byte range of the file.
    pub(crate) fn arena_name(&mut self, s: &str) -> Name {
        let (off, len) = (self.t.arena.len(), s.len());
        match (u32::try_from(off), u32::try_from(len)) {
            (Ok(off), Ok(len)) if len < ARENA_BIT && off < ARENA_BIT => {
                self.t.arena.push_str(s);
                Name { off, len: len | ARENA_BIT }
            }
            _ => Name::EMPTY,
        }
    }

    /// The NUL-terminated string at file offset `off`, not reaching `end`.
    /// `None` when the offset is out of range, the terminator is missing, or the scan budget of
    /// the file is spent.
    pub(crate) fn cstr_in(&mut self, off: u64, end: u64) -> Option<Name> {
        let end = end.min(self.data.len() as u64);
        let bytes = read::slice(self.data, off, end.checked_sub(off)?)?;
        let len = read::cstr_len(bytes)?;
        self.scan_budget = self.scan_budget.checked_sub(len as u64 + 1)?;
        Some(self.name_ref(off, bytes.get(..len)?))
    }

    /// The NUL-terminated string at a virtual address; it must end inside its mapping.
    pub(crate) fn cstr_va(&mut self, va: u64) -> Option<Name> {
        let off = self.t.map.file_offset(va)?;
        let avail = self.t.map.tail(self.data, va)?.len() as u64;
        self.cstr_in(off, off.checked_add(avail)?)
    }

    /// A fixed-width name field at a file offset, cut at its first NUL.
    pub(crate) fn fixed_name(&mut self, off: u64, width: u64) -> Name {
        let Some(field) = read::slice(self.data, off, width) else { return Name::EMPTY };
        let len = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        self.name_ref(off, field.get(..len).unwrap_or(field))
    }

    pub(crate) fn name_bytes(&self, name: Name) -> &[u8] {
        self.t.name_bytes(self.data, name)
    }

    // ---- address-space reads -----------------------------------------------------------------

    /// `len` file-backed bytes at `va`.
    pub(crate) fn va_slice(&self, va: u64, len: u64) -> Option<&'d [u8]> {
        self.t.map.slice(self.data, va, len)
    }

    pub(crate) fn va_u32(&self, va: u64) -> Option<u32> {
        self.t.map.u32(self.data, va)
    }

    pub(crate) fn va_u64(&self, va: u64) -> Option<u64> {
        self.t.map.u64(self.data, va)
    }

    /// The pointer stored at `va` as the loaded image would see it: the rebased target when `va`
    /// is a pointer slot, the raw bytes otherwise. Needs sorted pointer slots.
    pub(crate) fn va_pointer(&self, va: u64) -> Option<u64> {
        self.t.pointer_slot(va).or_else(|| self.va_u64(va))
    }

    // ---- rows --------------------------------------------------------------------------------

    pub(crate) fn entry(&mut self, va: u64, kind: EntryKind) {
        self.t.entries.push(EntryPoint { va, kind });
    }

    /// Most elements an array of pointers stored in the file can have. Loops over arrays whose
    /// length comes from a header use it: the array may lie in zero-fill, where every read
    /// succeeds and the claimed length is the only bound.
    pub(crate) fn max_pointers(&self) -> u64 {
        self.data.len() as u64 / 8 + 1
    }

    pub(crate) fn hint(&mut self, start: u64, end: u64, source: HintSource, flags: HintFlags) {
        self.t.hints.push(FuncHint { start, end, source, flags, unwind: NO_INDEX });
    }

    pub(crate) fn hint_with_unwind(&mut self, mut hint: FuncHint, unwind: UnwindInfo) {
        if let Ok(index) = u32::try_from(self.t.unwind.len()) {
            hint.unwind = index;
            self.t.unwind.push(unwind);
        }
        self.t.hints.push(hint);
    }

    /// Records `[va, va + size)` as data if it lies in executable memory.
    pub(crate) fn data_in_code(&mut self, va: u64, size: u64, kind: DataKind) {
        if size > 0 && self.t.map.is_executable(va) {
            self.t.data_ranges.push(DataRange { va, size, kind });
        }
    }

    /// Sorts the pointer slots and drops duplicates (the first record of a slot wins).
    pub(crate) fn sort_pointer_slots(&mut self) {
        let slots = &mut self.t.pointer_slots;
        if !slots.is_sorted_by(|a, b| a.slot < b.slot) {
            slots.sort_by_key(|p| p.slot);
            slots.dedup_by_key(|p| p.slot);
        }
    }

    /// Builds the slot index of the imports pushed so far.
    pub(crate) fn index_import_slots(&mut self) {
        let mut index: Vec<(u64, u32)> =
            self.t.imports.iter().enumerate().map(|(i, imp)| (imp.slot, i as u32)).collect();
        index.sort_unstable();
        index.dedup_by_key(|&mut (slot, _)| slot);
        self.t.import_slots = index;
    }

    /// Attaches a callable stub to an import.
    pub(crate) fn stub(&mut self, stub: u64, import: u32) {
        if let Some(row) = self.t.imports.get_mut(import as usize) {
            if row.stub == NO_ADDR {
                row.stub = stub;
            }
            self.t.import_stubs.push((stub, import));
        }
    }

    /// Sorts and indexes every table. Loaders call it last.
    pub(crate) fn finish(mut self) -> Tables {
        self.sort_pointer_slots();
        self.index_import_slots();
        let t = &mut self.t;

        // Entry points keep their order; an address listed twice for the same reason counts once.
        let mut order: Vec<u32> = (0..t.entries.len() as u32).collect();
        let key = |&i: &u32| t.entries.get(i as usize).map(|e| (e.va, e.kind));
        order.sort_by_key(key);
        order.dedup_by_key(|i| key(i));
        order.sort_unstable();
        t.entries = order.iter().filter_map(|&i| t.entries.get(i as usize).copied()).collect();

        t.import_stubs.sort_unstable();
        t.import_stubs.dedup_by_key(|&mut (stub, _)| stub);
        t.ifunc_slots.sort_unstable();
        t.ifunc_slots.dedup_by_key(|p| p.slot);

        let mut by_va: Vec<u32> = (0..t.sections.len() as u32)
            .filter(|&i| t.sections.get(i as usize).is_some_and(|s| s.size > 0 && s.addressable))
            .collect();
        by_va.sort_by_key(|&i| t.sections.get(i as usize).map(|s| s.va));
        t.sections_by_va = by_va;

        // Function symbols are hints too; they are added here so every format gets the same rule.
        for s in &t.symbols {
            if s.kind == SymbolKind::Function && t.map.is_executable(s.va) {
                let end = if s.size > 0 { s.va.saturating_add(s.size) } else { 0 };
                t.hints.push(FuncHint {
                    start: s.va,
                    end,
                    source: HintSource::Symbol,
                    flags: HintFlags::NONE,
                    unwind: NO_INDEX,
                });
            }
        }
        // The first symbol at an address is the preferred one: functions before objects, global
        // before weak before local, then table order (the sort is stable).
        t.symbols.sort_by_key(|s| (s.va, s.kind, s.binding, s.source));
        t.hints.sort_by_key(|h| (h.start, h.source, h.end));
        t.hints.dedup_by_key(|h| (h.start, h.source, h.end));

        t.data_ranges.sort_by_key(|r| (r.va, r.size));
        t.data_ranges.dedup();
        self.t
    }
}
