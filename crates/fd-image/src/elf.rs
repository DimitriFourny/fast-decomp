//! ELF64 x86-64 little-endian loader (`ET_EXEC` and `ET_DYN`).
//!
//! What the dynamic loader itself uses is read through the program headers and the dynamic segment
//! (mappings, dynamic symbols, relocations, initialisers), so a file without section headers still
//! loads with its imports. Section headers add what only they describe: section names, `.symtab`,
//! the PLT sections, `.gnu_debuglink`.

use crate::build::{
    Builder, ExportRow, IMPORT_COPY, IMPORT_WEAK, ImportRow, NO_INDEX, Name, SectionRow, SymbolRow,
};
use crate::eh_frame;
use crate::read::{self, le16, le32, le64};
use crate::types::*;

const EHDR_SIZE: u64 = 64;
const PHDR_SIZE: usize = 56;
const SHDR_SIZE: usize = 64;
const SYM_SIZE: usize = 24;
const RELA_SIZE: usize = 24;

const ET_REL: u16 = 1;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const ET_CORE: u16 = 4;
const EM_X86_64: u16 = 62;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_NOTE: u32 = 4;
const PT_TLS: u32 = 7;
const PT_GNU_EH_FRAME: u32 = 0x6474_e550;
const PT_GNU_RELRO: u32 = 0x6474_e552;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

const SHT_PROGBITS: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_RELA: u32 = 4;
const SHT_NOTE: u32 = 7;
const SHT_NOBITS: u32 = 8;
const SHT_DYNSYM: u32 = 11;
const SHT_INIT_ARRAY: u32 = 14;
const SHT_FINI_ARRAY: u32 = 15;
const SHT_PREINIT_ARRAY: u32 = 16;
const SHF_WRITE: u64 = 1;
const SHF_ALLOC: u64 = 2;
const SHF_EXECINSTR: u64 = 4;
const SHF_TLS: u64 = 0x400;

const SHN_UNDEF: u16 = 0;
const SHN_ABS: u16 = 0xfff1;
const SHN_COMMON: u16 = 0xfff2;

const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;
const STT_SECTION: u8 = 3;
const STT_FILE: u8 = 4;
const STT_COMMON: u8 = 5;
const STT_TLS: u8 = 6;
const STT_GNU_IFUNC: u8 = 10;
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;
const STB_GNU_UNIQUE: u8 = 10;

const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;
const DT_HASH: u64 = 4;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_STRSZ: u64 = 10;
const DT_INIT: u64 = 12;
const DT_FINI: u64 = 13;
const DT_JMPREL: u64 = 23;
const DT_INIT_ARRAY: u64 = 25;
const DT_FINI_ARRAY: u64 = 26;
const DT_INIT_ARRAYSZ: u64 = 27;
const DT_FINI_ARRAYSZ: u64 = 28;
const DT_PREINIT_ARRAY: u64 = 32;
const DT_PREINIT_ARRAYSZ: u64 = 33;
const DT_RELRSZ: u64 = 35;
const DT_RELR: u64 = 36;
const DT_GNU_HASH: u64 = 0x6fff_fef5;
const DT_VERSYM: u64 = 0x6fff_fff0;
const DT_VERNEED: u64 = 0x6fff_fffe;
const DT_VERNEEDNUM: u64 = 0x6fff_ffff;

const R_X86_64_64: u32 = 1;
const R_X86_64_COPY: u32 = 5;
const R_X86_64_GLOB_DAT: u32 = 6;
const R_X86_64_JUMP_SLOT: u32 = 7;
const R_X86_64_RELATIVE: u32 = 8;
const R_X86_64_IRELATIVE: u32 = 37;

const NT_GNU_BUILD_ID: u32 = 3;

/// A byte range of the file.
#[derive(Clone, Copy, Default)]
struct Span {
    off: u64,
    size: u64,
}

impl Span {
    fn end(self) -> u64 {
        self.off.saturating_add(self.size)
    }
}

/// A range of the address space.
#[derive(Clone, Copy, Default)]
struct VaRange {
    va: u64,
    size: u64,
}

impl VaRange {
    fn contains(self, va: u64) -> bool {
        va >= self.va && va - self.va < self.size
    }
}

/// A symbol table and its string table.
#[derive(Clone, Copy, Default)]
struct SymTab {
    syms: Span,
    strs: Span,
}

impl SymTab {
    fn count(self) -> u64 {
        self.syms.size / SYM_SIZE as u64
    }
}

struct Sym {
    name: u32,
    kind: u8,
    bind: u8,
    visibility: u8,
    shndx: u16,
    value: u64,
    size: u64,
}

impl Sym {
    fn parse(rec: &[u8]) -> Sym {
        Sym {
            name: le32(rec, 0),
            kind: rec[4] & 0xf,
            bind: rec[4] >> 4,
            visibility: rec[5] & 3,
            shndx: le16(rec, 6),
            value: le64(rec, 8),
            size: le64(rec, 16),
        }
    }

    fn is_defined(&self) -> bool {
        self.shndx != SHN_UNDEF
    }
}

/// What the section headers contribute beyond the section list.
#[derive(Default)]
struct SectionInfo {
    symtab: Option<SymTab>,
    dynsym: Option<(u64, SymTab)>,
    plt: Vec<VaRange>,
    eh_frame: Option<VaRange>,
    init_array: Option<VaRange>,
    fini_array: Option<VaRange>,
    preinit_array: Option<VaRange>,
    debuglink: Option<Span>,
    notes: Vec<Span>,
    /// Allocated `SHT_RELA` sections, for images without a dynamic segment.
    rela: Vec<Span>,
}

/// The dynamic segment, addresses as stored (virtual).
#[derive(Default)]
struct Dynamic {
    present: bool,
    strtab: u64,
    strsz: u64,
    symtab: u64,
    hash: u64,
    gnu_hash: u64,
    rela: VaRange,
    jmprel: VaRange,
    relr: VaRange,
    init: u64,
    fini: u64,
    init_array: VaRange,
    fini_array: VaRange,
    preinit_array: VaRange,
    versym: u64,
    verneed: u64,
    verneednum: u64,
}

/// Version requirements: version index -> (library, version name).
#[derive(Default)]
struct Versions {
    versym: Option<u64>,
    needs: Vec<(u16, Name, Name)>,
}

struct Segments {
    dynamic: Option<Span>,
    eh_frame_hdr: Option<VaRange>,
    notes: Vec<Span>,
}

pub(crate) fn load(data: &[u8]) -> Result<Builder<'_>, LoadError> {
    let header = read::slice(data, 0, EHDR_SIZE)
        .ok_or(LoadError::Malformed { what: "ELF header truncated", at: data.len() as u64 })?;
    check_supported(header)?;
    let mut b = Builder::new(data, Format::Elf, Arch::X86_64, Abi::SysV);

    let segments = load_segments(&mut b, header)?;
    let sections = load_sections(&mut b, header);
    let dynamic = parse_dynamic(&mut b, segments.dynamic);
    let dynsym = locate_dynsym(&mut b, &dynamic, &sections);

    for &needed in &dynamic_needed(&b, segments.dynamic) {
        if let Some(name) = b.cstr_in(dynsym.strs.off.saturating_add(needed), dynsym.strs.end()) {
            b.t.libraries.push(name);
        }
    }

    let versions = parse_versions(&mut b, &dynamic, dynsym);
    load_relocations(&mut b, &dynamic, &sections, dynsym, &versions);
    b.sort_pointer_slots();
    b.index_import_slots();

    if let Some(symtab) = sections.symtab {
        load_symbols(&mut b, symtab, SymbolSource::ElfSymtab);
    }
    load_symbols(&mut b, dynsym, SymbolSource::ElfDynsym);
    for plt in &sections.plt {
        scan_plt(&mut b, *plt);
    }
    load_entries(&mut b, le64(header, 24), &dynamic, &sections);
    load_eh_frame(&mut b, &segments, &sections);
    load_debug(&mut b, &segments, &sections);
    Ok(b)
}

fn check_supported(header: &[u8]) -> Result<(), LoadError> {
    let unsupported = |found: String| Err(LoadError::Unsupported { found });
    let (class, encoding) = (header[4], header[5]);
    let machine_field =
        if encoding == 2 { u16::from_be_bytes([header[18], header[19]]) } else { le16(header, 18) };
    let machine = machine_name(machine_field);
    match (class, encoding) {
        (2, 1) => {}
        (1, _) => return unsupported(format!("ELF32 ({machine})")),
        (2, 2) => return unsupported(format!("big-endian ELF64 ({machine})")),
        _ => return Err(LoadError::Malformed { what: "invalid ELF class or data encoding", at: 4 }),
    }
    if machine_field != EM_X86_64 {
        return unsupported(format!("ELF64 for {machine}"));
    }
    match le16(header, 16) {
        ET_EXEC | ET_DYN => Ok(()),
        ET_REL => unsupported("ELF64 x86-64 relocatable object (ET_REL), not a linked image".to_string()),
        ET_CORE => unsupported("ELF64 x86-64 core dump (ET_CORE)".to_string()),
        other => unsupported(format!("ELF64 x86-64 file of type {other:#x}")),
    }
}

fn machine_name(machine: u16) -> String {
    let name = match machine {
        3 => "x86",
        8 => "MIPS",
        20 => "PowerPC",
        21 => "PowerPC64",
        40 => "ARM",
        62 => "x86-64",
        183 => "AArch64",
        243 => "RISC-V",
        258 => "LoongArch",
        other => return format!("machine {other}"),
    };
    name.to_string()
}

// ---- segments and mappings ---------------------------------------------------------------------

fn load_segments(b: &mut Builder<'_>, header: &[u8]) -> Result<Segments, LoadError> {
    let data = b.data;
    let (phoff, phentsize) = (le64(header, 32), le16(header, 54) as usize);
    let mut phnum = le16(header, 56) as u64;
    if phnum == 0xffff {
        // PN_XNUM: the real count is in the first section header.
        let shoff = le64(header, 40);
        phnum = read::u32(data, shoff.saturating_add(44)).map_or(0, u64::from);
    }
    if phentsize < PHDR_SIZE {
        return Err(LoadError::Malformed { what: "program header entries are too small", at: 54 });
    }
    let (phdrs, clamped) = read::records(data, phoff, phnum, phentsize);
    if clamped {
        b.warn(Table::Headers, "program header table truncated", phoff);
    }

    let mut raw = Vec::new();
    let mut segments = Segments { dynamic: None, eh_frame_hdr: None, notes: Vec::new() };
    let mut relro: Option<VaRange> = None;
    let mut base = u64::MAX;
    for ph in phdrs {
        let (kind, flags) = (le32(ph, 0), le32(ph, 4));
        let (offset, vaddr, filesz, memsz) = (le64(ph, 8), le64(ph, 16), le64(ph, 32), le64(ph, 40));
        match kind {
            PT_LOAD => {
                if filesz > memsz {
                    b.warn(Table::Mappings, "segment file size exceeds its memory size", offset);
                }
                let mut perm = Perm::NONE;
                for (bit, p) in [(PF_R, Perm::R), (PF_W, Perm::W), (PF_X, Perm::X)] {
                    if flags & bit != 0 {
                        perm = perm.union(p);
                    }
                }
                base = base.min(vaddr & !0xfff);
                raw.push(Mapping { va: vaddr, mem_size: memsz, file_off: offset, file_size: filesz, perm });
            }
            PT_DYNAMIC => segments.dynamic = Some(Span { off: offset, size: filesz }),
            PT_NOTE => segments.notes.push(Span { off: offset, size: filesz }),
            PT_GNU_EH_FRAME => segments.eh_frame_hdr = Some(VaRange { va: vaddr, size: memsz }),
            PT_GNU_RELRO => relro = Some(VaRange { va: vaddr, size: memsz }),
            PT_TLS => {
                b.t.tls = Some(Tls {
                    template_va: vaddr,
                    template_size: filesz.min(memsz),
                    mem_size: memsz,
                    align: le64(ph, 48),
                    index_va: None,
                });
            }
            _ => {}
        }
    }
    if raw.is_empty() {
        return Err(LoadError::Malformed { what: "no PT_LOAD segment", at: phoff });
    }
    if let Some(relro) = relro {
        // The loader protects whole pages: the range ends at the last page boundary inside it.
        let end = relro.va.saturating_add(relro.size) & !0xfff;
        raw = split_relro(raw, relro.va, end);
    }
    b.t.image_base = base;
    b.set_mappings(raw);
    Ok(segments)
}

/// Marks `[start, end)` of the writable mappings as read-only after relocation.
fn split_relro(raw: Vec<Mapping>, start: u64, end: u64) -> Vec<Mapping> {
    let mut out = Vec::with_capacity(raw.len() + 2);
    for m in raw {
        let m_end = m.va.saturating_add(m.mem_size);
        let (from, to) = (start.max(m.va), end.min(m_end));
        if from >= to || !m.perm.writable() {
            out.push(m);
            continue;
        }
        let relro = m.perm.without(Perm::W).union(Perm::RELRO);
        let pieces = [(m.va, from, m.perm), (from, to, relro), (to, m_end, m.perm)];
        for (lo, hi, perm) in pieces {
            if lo < hi {
                let skip = lo - m.va;
                out.push(Mapping {
                    va: lo,
                    mem_size: hi - lo,
                    file_off: m.file_off.saturating_add(skip),
                    file_size: m.file_size.min(m.mem_size).saturating_sub(skip).min(hi - lo),
                    perm,
                });
            }
        }
    }
    out
}

// ---- sections ----------------------------------------------------------------------------------

fn load_sections(b: &mut Builder<'_>, header: &[u8]) -> SectionInfo {
    let data = b.data;
    let mut info = SectionInfo::default();
    let (shoff, shentsize) = (le64(header, 40), le16(header, 58) as usize);
    if shoff == 0 {
        return info;
    }
    if shentsize < SHDR_SIZE {
        b.warn(Table::Sections, "section header entries are too small", 58);
        return info;
    }
    let Some(first) = read::slice(data, shoff, SHDR_SIZE as u64) else {
        b.warn(Table::Sections, "section header table outside the file", shoff);
        return info;
    };
    // Counts that do not fit the 16-bit header fields live in section 0.
    let shnum = match le16(header, 60) {
        0 => le64(first, 32),
        n => n as u64,
    };
    let shstrndx = match le16(header, 62) {
        0xffff => le32(first, 40) as u64,
        n => n as u64,
    };
    let (shdrs, clamped) = read::records(data, shoff, shnum, shentsize);
    if clamped {
        b.warn(Table::Sections, "section header table truncated", shoff);
    }
    let shdr_at = |index: u64| {
        let off = shoff.checked_add(index.checked_mul(shentsize as u64)?)?;
        if index < shnum { read::slice(data, off, SHDR_SIZE as u64) } else { None }
    };
    let span_of = |sh: &[u8]| Span { off: le64(sh, 24), size: le64(sh, 32) };
    let names = shdr_at(shstrndx).map(span_of).unwrap_or_default();

    b.t.sections.reserve(shdrs.len());
    for sh in shdrs.skip(1) {
        let (kind, flags) = (le32(sh, 4), le64(sh, 8));
        let (addr, span, link) = (le64(sh, 16), span_of(sh), le32(sh, 40) as u64);
        let name =
            b.cstr_in(names.off.saturating_add(le32(sh, 0) as u64), names.end()).unwrap_or(Name::EMPTY);
        let va_range = VaRange { va: addr, size: span.size };
        let strs = || shdr_at(link).map(span_of).unwrap_or_default();
        match kind {
            SHT_SYMTAB => info.symtab = Some(SymTab { syms: span, strs: strs() }),
            SHT_DYNSYM => info.dynsym = Some((addr, SymTab { syms: span, strs: strs() })),
            SHT_NOTE => info.notes.push(span),
            SHT_INIT_ARRAY => info.init_array = Some(va_range),
            SHT_FINI_ARRAY => info.fini_array = Some(va_range),
            SHT_PREINIT_ARRAY => info.preinit_array = Some(va_range),
            SHT_RELA if flags & SHF_ALLOC != 0 => info.rela.push(span),
            _ => {}
        }
        let executable = flags & SHF_EXECINSTR != 0;
        match b.name_bytes(name) {
            b".plt" | b".plt.sec" | b".plt.got" | b".plt.bnd" if executable && kind == SHT_PROGBITS => {
                info.plt.push(va_range);
            }
            b".eh_frame" if flags & SHF_ALLOC != 0 && kind != SHT_NOBITS => info.eh_frame = Some(va_range),
            b".gnu_debuglink" => info.debuglink = Some(span),
            b".debug_info" | b".zdebug_info" => b.t.debug.has_dwarf = true,
            _ => {}
        }
        if flags & SHF_ALLOC == 0 {
            continue;
        }
        let nobits = kind == SHT_NOBITS;
        let tls = flags & SHF_TLS != 0;
        let section_kind = if tls {
            SectionKind::Other
        } else if executable {
            SectionKind::Code
        } else if nobits {
            SectionKind::Bss
        } else if flags & SHF_WRITE != 0 {
            if matches!(kind, SHT_PROGBITS | SHT_INIT_ARRAY | SHT_FINI_ARRAY | SHT_PREINIT_ARRAY) {
                SectionKind::Data
            } else {
                SectionKind::Other
            }
        } else if kind == SHT_PROGBITS {
            SectionKind::ReadOnlyData
        } else {
            SectionKind::Other
        };
        let mut perm = Perm::R;
        if flags & SHF_WRITE != 0 {
            perm = perm.union(Perm::W);
        }
        if executable {
            perm = perm.union(Perm::X);
        }
        b.t.sections.push(SectionRow {
            name,
            segment: Name::EMPTY,
            va: addr,
            size: span.size,
            file_off: span.off,
            file_size: if nobits { 0 } else { span.size },
            flags,
            kind: section_kind,
            perm,
            // `.tbss` occupies no address space: its address range belongs to whatever follows
            // the TLS template.
            addressable: !(tls && nobits),
        });
    }
    info
}

// ---- dynamic segment ---------------------------------------------------------------------------

fn dynamic_entries(data: &[u8], span: Option<Span>) -> impl Iterator<Item = (u64, u64)> + '_ {
    let span = span.unwrap_or_default();
    let (entries, _) = read::records(data, span.off, span.size / 16, 16);
    entries.map(|e| (le64(e, 0), le64(e, 8))).take_while(|&(tag, _)| tag != DT_NULL)
}

fn parse_dynamic(b: &mut Builder<'_>, span: Option<Span>) -> Dynamic {
    let mut d = Dynamic { present: span.is_some(), ..Dynamic::default() };
    for (tag, value) in dynamic_entries(b.data, span) {
        match tag {
            DT_STRTAB => d.strtab = value,
            DT_STRSZ => d.strsz = value,
            DT_SYMTAB => d.symtab = value,
            DT_HASH => d.hash = value,
            DT_GNU_HASH => d.gnu_hash = value,
            DT_RELA => d.rela.va = value,
            DT_RELASZ => d.rela.size = value,
            DT_JMPREL => d.jmprel.va = value,
            DT_PLTRELSZ => d.jmprel.size = value,
            DT_RELR => d.relr.va = value,
            DT_RELRSZ => d.relr.size = value,
            DT_INIT => d.init = value,
            DT_FINI => d.fini = value,
            DT_INIT_ARRAY => d.init_array.va = value,
            DT_INIT_ARRAYSZ => d.init_array.size = value,
            DT_FINI_ARRAY => d.fini_array.va = value,
            DT_FINI_ARRAYSZ => d.fini_array.size = value,
            DT_PREINIT_ARRAY => d.preinit_array.va = value,
            DT_PREINIT_ARRAYSZ => d.preinit_array.size = value,
            DT_VERSYM => d.versym = value,
            DT_VERNEED => d.verneed = value,
            DT_VERNEEDNUM => d.verneednum = value,
            _ => {}
        }
    }
    if let Some(span) = span
        && read::slice(b.data, span.off, span.size).is_none()
    {
        b.warn(Table::Dynamic, "dynamic segment truncated", span.off);
    }
    d
}

/// String-table offsets of the `DT_NEEDED` entries, in order.
fn dynamic_needed(b: &Builder<'_>, span: Option<Span>) -> Vec<u64> {
    dynamic_entries(b.data, span).filter(|&(tag, _)| tag == DT_NEEDED).map(|(_, value)| value).collect()
}

/// Finds the dynamic symbol table. The dynamic segment gives its address but not its size, which
/// comes from the section header when one matches, else from the hash tables.
fn locate_dynsym(b: &mut Builder<'_>, d: &Dynamic, sections: &SectionInfo) -> SymTab {
    if !d.present || d.symtab == 0 {
        return sections.dynsym.map(|(_, tab)| tab).unwrap_or_default();
    }
    let (Some(sym_off), Some(str_off)) = (b.t.map.file_offset(d.symtab), b.t.map.file_offset(d.strtab))
    else {
        b.warn(Table::Dynamic, "dynamic symbol or string table is not file-backed", d.symtab);
        return SymTab::default();
    };
    let str_avail = b.t.map.tail(b.data, d.strtab).map_or(0, |t| t.len() as u64);
    let strs = Span { off: str_off, size: if d.strsz != 0 { d.strsz.min(str_avail) } else { str_avail } };
    let count = match sections.dynsym {
        Some((addr, tab)) if addr == d.symtab => Some(tab.count()),
        _ => None,
    }
    .or_else(|| sysv_hash_symbol_count(b, d.hash))
    .or_else(|| gnu_hash_symbol_count(b, d.gnu_hash))
    .or_else(|| {
        // No table says how many symbols there are; linkers put the strings right after them.
        d.strtab.checked_sub(d.symtab).map(|bytes| bytes / SYM_SIZE as u64)
    });
    let Some(count) = count else {
        b.warn(Table::Dynamic, "cannot size the dynamic symbol table", d.symtab);
        return SymTab::default();
    };
    let avail = b.t.map.tail(b.data, d.symtab).map_or(0, |t| t.len() as u64);
    SymTab { syms: Span { off: sym_off, size: count.saturating_mul(SYM_SIZE as u64).min(avail) }, strs }
}

fn sysv_hash_symbol_count(b: &Builder<'_>, hash: u64) -> Option<u64> {
    if hash == 0 {
        return None;
    }
    // nbucket, nchain: one chain entry per symbol.
    b.va_u32(hash.checked_add(4)?).map(u64::from)
}

fn gnu_hash_symbol_count(b: &Builder<'_>, hash: u64) -> Option<u64> {
    if hash == 0 {
        return None;
    }
    let table = b.t.map.tail(b.data, hash)?;
    let (nbuckets, symoffset, bloom_size) =
        (read::u32(table, 0)? as u64, read::u32(table, 4)? as u64, read::u32(table, 8)? as u64);
    let buckets = 16 + bloom_size * 8;
    let chains = buckets + nbuckets * 4;
    let (bucket_entries, clamped) = read::records(table, buckets, nbuckets, 4);
    if clamped {
        return None;
    }
    let last_chain_start = bucket_entries.map(|e| le32(e, 0) as u64).max().unwrap_or(0);
    if last_chain_start < symoffset {
        return Some(symoffset);
    }
    // The chain of the highest bucket ends at the entry with the low bit set: the last symbol.
    let mut index = last_chain_start;
    loop {
        let entry = read::u32(table, chains.checked_add((index - symoffset).checked_mul(4)?)?)?;
        if entry & 1 != 0 {
            return Some(index + 1);
        }
        index += 1;
    }
}

fn parse_versions(b: &mut Builder<'_>, d: &Dynamic, dynsym: SymTab) -> Versions {
    let mut versions = Versions::default();
    if d.versym == 0 || d.verneed == 0 {
        return versions;
    }
    versions.versym = b.t.map.file_offset(d.versym);
    let Some(table) = b.t.map.tail(b.data, d.verneed) else {
        b.warn(Table::Imports, "version requirements are not file-backed", d.verneed);
        return versions;
    };
    // Version indices are 15 bits, so a valid chain has fewer records than that; the cap also
    // bounds a chain whose `next` offsets are crafted to revisit records.
    let mut budget = 1u32 << 15;
    let mut need_off = 0u64;
    let name_at = |b: &mut Builder<'_>, off: u32| {
        b.cstr_in(dynsym.strs.off.saturating_add(off as u64), dynsym.strs.end())
    };
    for _ in 0..d.verneednum {
        let Some(need) = read::slice(table, need_off, 16) else {
            b.warn(Table::Imports, "invalid version-need chain", d.verneed.saturating_add(need_off));
            break;
        };
        let (count, file, aux, next) = (le16(need, 2), le32(need, 4), le32(need, 8), le32(need, 12));
        let library = name_at(b, file).unwrap_or(Name::EMPTY);
        let mut aux_off = need_off.saturating_add(aux as u64);
        for _ in 0..count {
            let Some(rec) = read::slice(table, aux_off, 16) else {
                b.warn(Table::Imports, "invalid version-need chain", d.verneed.saturating_add(aux_off));
                break;
            };
            if budget == 0 {
                b.warn(Table::Imports, "version-need chain too long", d.verneed);
                return versions;
            }
            budget -= 1;
            let (index, name, aux_next) = (le16(rec, 6) & 0x7fff, le32(rec, 8), le32(rec, 12));
            let version = name_at(b, name).unwrap_or(Name::EMPTY);
            versions.needs.push((index, library, version));
            if aux_next == 0 {
                break;
            }
            aux_off = aux_off.saturating_add(aux_next as u64);
        }
        if next == 0 {
            break;
        }
        need_off = need_off.saturating_add(next as u64);
    }
    versions.needs.sort_by_key(|&(index, _, _)| index);
    versions
}

impl Versions {
    /// Library and version an undefined dynamic symbol is required from.
    fn of_symbol(&self, data: &[u8], symbol: u64) -> Option<(Name, Name)> {
        let entry = read::u16(data, self.versym?.checked_add(symbol.checked_mul(2)?)?)? & 0x7fff;
        if entry < 2 {
            return None; // 0 local, 1 global: unversioned
        }
        let i = self.needs.binary_search_by_key(&entry, |&(index, _, _)| index).ok()?;
        self.needs.get(i).map(|&(_, library, version)| (library, version))
    }
}

// ---- relocations and imports -------------------------------------------------------------------

fn load_relocations(
    b: &mut Builder<'_>,
    d: &Dynamic,
    sections: &SectionInfo,
    dynsym: SymTab,
    versions: &Versions,
) {
    if d.present {
        for table in [d.rela, d.jmprel] {
            if table.size == 0 {
                continue;
            }
            match b.t.map.file_offset(table.va) {
                Some(off) => load_rela(b, Span { off, size: table.size }, dynsym, versions),
                None => b.warn(Table::Relocations, "relocation table is not file-backed", table.va),
            }
        }
        if d.relr.size != 0 {
            match b.t.map.file_offset(d.relr.va) {
                Some(off) => load_relr(b, Span { off, size: d.relr.size }),
                None => b.warn(Table::Relocations, "RELR table is not file-backed", d.relr.va),
            }
        }
    } else {
        // A static executable: its only run-time relocations are the IRELATIVE ones of `.rela.plt`.
        for &table in &sections.rela {
            load_rela(b, table, dynsym, versions);
        }
    }
}

fn load_rela(b: &mut Builder<'_>, table: Span, dynsym: SymTab, versions: &Versions) {
    let data = b.data;
    let (relocs, clamped) = read::records(data, table.off, table.size / RELA_SIZE as u64, RELA_SIZE);
    if clamped {
        b.warn(Table::Relocations, "relocation table truncated", table.off);
    }
    for rela in relocs {
        let (slot, info, addend) = (le64(rela, 0), le64(rela, 8), le64(rela, 16));
        let (kind, symbol) = (info as u32, info >> 32);
        match kind {
            R_X86_64_RELATIVE => b.t.pointer_slots.push(PointerSlot { slot, target: addend }),
            R_X86_64_IRELATIVE => {
                b.t.ifunc_slots.push(PointerSlot { slot, target: addend });
                if b.t.map.is_executable(addend) {
                    b.hint(addend, 0, HintSource::IfuncResolver, HintFlags::NONE);
                }
            }
            R_X86_64_64 | R_X86_64_GLOB_DAT | R_X86_64_JUMP_SLOT | R_X86_64_COPY => {
                let sym = symbol
                    .checked_mul(SYM_SIZE as u64)
                    .filter(|&off| symbol != 0 && off < dynsym.syms.size)
                    .and_then(|off| read::slice(data, dynsym.syms.off.checked_add(off)?, SYM_SIZE as u64));
                let Some(sym) = sym.map(Sym::parse) else {
                    b.warn(
                        Table::Relocations,
                        "relocation names a symbol outside the dynamic symbol table",
                        slot,
                    );
                    continue;
                };
                symbol_relocation(b, kind, slot, addend, symbol, &sym, dynsym, versions);
            }
            // TLS offsets and the rest patch values, not code or data pointers.
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn symbol_relocation(
    b: &mut Builder<'_>,
    kind: u32,
    slot: u64,
    addend: u64,
    symbol: u64,
    sym: &Sym,
    dynsym: SymTab,
    versions: &Versions,
) {
    if sym.kind == STT_TLS {
        return;
    }
    if kind == R_X86_64_64 && sym.is_defined() {
        // A pointer to a symbol of this image. Another module could interpose it; like every
        // static tool we take the local definition.
        b.t.pointer_slots.push(PointerSlot { slot, target: sym.value.wrapping_add(addend) });
        return;
    }
    let Some(name) = b.cstr_in(dynsym.strs.off.saturating_add(sym.name as u64), dynsym.strs.end()) else {
        b.warn(Table::Imports, "import name outside the dynamic string table", slot);
        return;
    };
    let mut row = ImportRow::new(Name::EMPTY, name, slot);
    if kind == R_X86_64_64 {
        row.addend = addend as i64;
    }
    if let Some((library, version)) = versions.of_symbol(b.data, symbol) {
        row.library = library;
        row.version = version;
    }
    if sym.bind == STB_WEAK {
        row.flags |= IMPORT_WEAK;
    }
    if kind == R_X86_64_COPY {
        row.flags |= IMPORT_COPY;
    } else if sym.is_defined() && sym.kind != STT_GNU_IFUNC {
        row.defined_at = sym.value;
    }
    b.t.imports.push(row);
}

/// `DT_RELR`: a compact list of addresses that hold relative pointers. The addend is the value
/// already stored at each address.
fn load_relr(b: &mut Builder<'_>, table: Span) {
    let (entries, clamped) = read::records(b.data, table.off, table.size / 8, 8);
    if clamped {
        b.warn(Table::Relocations, "RELR table truncated", table.off);
    }
    let mut next = 0u64;
    for entry in entries.map(|e| le64(e, 0)) {
        if entry & 1 == 0 {
            relr_slot(b, entry);
            next = entry.wrapping_add(8);
            continue;
        }
        // A bitmap: bit i (1..=63) marks the word at `next + 8 * (i - 1)`.
        let mut bits = entry >> 1;
        let mut slot = next;
        while bits != 0 {
            if bits & 1 != 0 {
                relr_slot(b, slot);
            }
            bits >>= 1;
            slot = slot.wrapping_add(8);
        }
        next = next.wrapping_add(63 * 8);
    }
}

fn relr_slot(b: &mut Builder<'_>, slot: u64) {
    match b.va_slice(slot, 8) {
        Some(bytes) => b.t.pointer_slots.push(PointerSlot { slot, target: le64(bytes, 0) }),
        None => b.warn(Table::Relocations, "RELR entry outside file-backed memory", slot),
    }
}

// ---- symbols and exports -----------------------------------------------------------------------

fn load_symbols(b: &mut Builder<'_>, tab: SymTab, source: SymbolSource) {
    let data = b.data;
    let (syms, clamped) = read::records(data, tab.syms.off, tab.count(), SYM_SIZE);
    if clamped {
        b.warn(Table::Symbols, "symbol table truncated", tab.syms.off);
    }
    b.t.symbols.reserve(syms.len());
    for rec in syms {
        let sym = Sym::parse(rec);
        if matches!(sym.shndx, SHN_UNDEF | SHN_ABS | SHN_COMMON) || sym.name == 0 {
            continue;
        }
        let kind = match sym.kind {
            STT_FUNC | STT_GNU_IFUNC => SymbolKind::Function,
            STT_OBJECT | STT_COMMON => SymbolKind::Object,
            STT_SECTION | STT_FILE => continue,
            _ => SymbolKind::Other,
        };
        let Some(name) = b.cstr_in(tab.strs.off.saturating_add(sym.name as u64), tab.strs.end()) else {
            b.warn(Table::Symbols, "symbol name outside its string table", tab.syms.off);
            continue;
        };
        let binding = match sym.bind {
            STB_GLOBAL | STB_GNU_UNIQUE => Binding::Global,
            STB_WEAK => Binding::Weak,
            _ => Binding::Local,
        };
        let row = SymbolRow { va: sym.value, size: sym.size, name, kind, binding, source };
        if sym.kind == STT_TLS {
            b.t.tls_symbols.push(row);
            continue;
        }
        // Default or protected visibility on a non-local dynamic symbol: other modules can bind it.
        if source == SymbolSource::ElfDynsym && binding != Binding::Local && matches!(sym.visibility, 0 | 3) {
            b.t.exports.push(ExportRow { name, forwarder: None, va: sym.value, ordinal: NO_INDEX, kind });
        }
        b.t.symbols.push(row);
    }
}

// ---- PLT stubs ---------------------------------------------------------------------------------

/// Finds the callable stub of each import in one PLT section.
///
/// Every PLT flavour (`.plt` of a lazy-binding image, `.plt.sec` of an IBT image, `.plt.got`, the
/// MPX `.plt.bnd`) has entries of 8 or 16 bytes, aligned to their size, that are
/// `[endbr64] [bnd] jmp qword ptr [rip + disp32]` followed by padding or by the lazy-binding
/// `push; jmp`. An entry is a stub exactly when its jump goes through the slot of an import.
/// Entries that fail either test (the PLT0 header, IBT `.plt` entries, IRELATIVE entries) are not
/// stubs.
fn scan_plt(b: &mut Builder<'_>, section: VaRange) {
    const ENDBR64: [u8; 4] = [0xf3, 0x0f, 0x1e, 0xfa];
    let Some(mapped) = b.t.map.tail(b.data, section.va) else { return };
    let len = usize::try_from(section.size).map_or(mapped.len(), |n| n.min(mapped.len()));
    let Some(bytes) = mapped.get(..len) else { return };
    for (index, entry) in bytes.chunks(8).enumerate() {
        let entry_off = index * 8;
        let mut at = entry_off;
        if entry.starts_with(&ENDBR64) {
            at += 4;
        }
        if bytes.get(at) == Some(&0xf2) {
            at += 1;
        }
        if bytes.get(at..at + 2) != Some(&[0xff, 0x25]) {
            continue;
        }
        let Some(disp) = read::u32(bytes, at as u64 + 2) else { continue };
        let next_insn = section.va.wrapping_add(at as u64 + 6);
        let slot = next_insn.wrapping_add(disp as i32 as u64);
        if let Some(import) = b.t.import_index_by_slot(slot) {
            b.stub(section.va.wrapping_add(entry_off as u64), import);
        }
    }
}

// ---- entry points ------------------------------------------------------------------------------

fn load_entries(b: &mut Builder<'_>, entry: u64, d: &Dynamic, sections: &SectionInfo) {
    if b.t.map.is_executable(entry) {
        b.entry(entry, EntryKind::Main);
    }
    for (va, kind) in [(d.init, EntryKind::Init), (d.fini, EntryKind::Fini)] {
        if va != 0 && b.t.map.is_executable(va) {
            b.entry(va, kind);
        }
    }
    let pick = |dynamic: VaRange, section: Option<VaRange>| {
        if d.present && dynamic.size != 0 { dynamic } else { section.unwrap_or_default() }
    };
    let arrays = [
        (pick(d.preinit_array, sections.preinit_array), EntryKind::PreinitArray),
        (pick(d.init_array, sections.init_array), EntryKind::InitArray),
        (pick(d.fini_array, sections.fini_array), EntryKind::FiniArray),
    ];
    for (array, kind) in arrays {
        let mut va = array.va;
        for _ in 0..(array.size / 8).min(b.max_pointers()) {
            // Unreadable means the array left the image: no later element is readable either.
            let Some(target) = b.va_pointer(va) else {
                b.warn(Table::Entries, "initialiser array outside the image", va);
                break;
            };
            // 0 and -1 are the conventional "no function" fillers.
            if b.t.map.is_executable(target) {
                b.entry(target, kind);
            }
            va = va.wrapping_add(8);
        }
    }
}

// ---- unwind tables -----------------------------------------------------------------------------

fn load_eh_frame(b: &mut Builder<'_>, segments: &Segments, sections: &SectionInfo) {
    let hdr = segments.eh_frame_hdr.filter(|h| h.size != 0);
    // Without a section header the table's extent is unknown: it runs to its terminator.
    let (start, size, bounded) = match (sections.eh_frame, hdr) {
        (Some(section), _) => (section.va, section.size, true),
        (None, Some(hdr)) => match eh_frame::start_from_hdr(b, hdr.va) {
            Some(start) => (start, u64::MAX, false),
            None => {
                b.warn(Table::Unwind, "cannot locate .eh_frame from .eh_frame_hdr", hdr.va);
                return;
            }
        },
        (None, None) => return,
    };
    let Some(mapped) = b.t.map.tail(b.data, start) else {
        b.warn(Table::Unwind, ".eh_frame is not file-backed", start);
        return;
    };
    let table = mapped.get(..usize::try_from(size).unwrap_or(usize::MAX).min(mapped.len())).unwrap_or(mapped);
    let datarel = hdr.map_or(0, |h| h.va);
    let first = b.t.hints.len();
    eh_frame::parse(b, table, start, datarel, bounded);
    for hint in b.t.hints.get_mut(first..).unwrap_or(&mut []) {
        if sections.plt.iter().any(|plt| plt.contains(hint.start)) {
            hint.flags = hint.flags.union(HintFlags::STUBS);
        }
    }
}

// ---- debug pointers ----------------------------------------------------------------------------

fn load_debug(b: &mut Builder<'_>, segments: &Segments, sections: &SectionInfo) {
    let data = b.data;
    for notes in segments.notes.iter().chain(&sections.notes) {
        if b.t.debug.build_id.is_some() {
            break;
        }
        b.t.debug.build_id = find_build_id(data, *notes);
    }
    if let Some(link) = sections.debuglink
        && let Some(name) = b.cstr_in(link.off, link.end())
    {
        // The CRC follows the name, aligned to 4 bytes.
        let name_len = b.name_bytes(name).len() as u64;
        let crc_off = link.off.saturating_add((name_len + 1 + 3) & !3);
        match read::u32(data, crc_off).filter(|_| crc_off.saturating_add(4) <= link.end()) {
            Some(crc) => b.t.debug.debuglink = Some((name, crc)),
            None => b.warn(Table::Debug, ".gnu_debuglink truncated", link.off),
        }
    }
}

/// File range of the `NT_GNU_BUILD_ID` descriptor among the notes in `span`.
fn find_build_id(data: &[u8], span: Span) -> Option<(u64, u64)> {
    let notes = read::slice(data, span.off, span.size)?;
    let mut pos = 0u64;
    while let Some(note) = read::slice(notes, pos, 12) {
        let (namesz, descsz, kind) = (le32(note, 0) as u64, le32(note, 4) as u64, le32(note, 8));
        let name_off = pos + 12;
        let desc_off = name_off.checked_add((namesz + 3) & !3)?;
        let desc = read::slice(notes, desc_off, descsz)?;
        if kind == NT_GNU_BUILD_ID
            && read::slice(notes, name_off, namesz) == Some(b"GNU\0")
            && !desc.is_empty()
        {
            return Some((span.off + desc_off, descsz));
        }
        pos = desc_off.checked_add((descsz + 3) & !3)?;
    }
    None
}
