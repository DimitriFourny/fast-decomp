//! Mach-O 64-bit arm64 loader, thin or as the arm64 slice of a fat file.
//!
//! Offsets inside a Mach-O are relative to the start of its slice. `Slice` keeps that view for
//! parsing and converts to file offsets wherever something is stored in the tables.

use crate::build::{
    Builder, ExportRow, IMPORT_WEAK, ImportRow, NO_ADDR, NO_INDEX, Name, SectionRow, SymbolRow,
};
use crate::macho_fixups;
use crate::read::{self, Cursor, le16, le32, le64};
use crate::types::*;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const MH_MAGIC_32: u32 = 0xfeed_face;
const MH_CIGAM_64: u32 = 0xcffa_edfe;
const MH_CIGAM_32: u32 = 0xcefa_edfe;
/// `FAT_MAGIC` / `FAT_MAGIC_64` are big-endian on disk; these are their little-endian readings.
const FAT_MAGIC_LE: u32 = 0xbeba_feca;
const FAT_MAGIC_64_LE: u32 = 0xbfba_feca;

const CPU_TYPE_ARM64: u32 = 0x0100_000c;

const MH_OBJECT: u32 = 1;
const MH_EXECUTE: u32 = 2;
const MH_DYLIB: u32 = 6;
const MH_DYLINKER: u32 = 7;
const MH_BUNDLE: u32 = 8;
const MH_DSYM: u32 = 10;
const MH_FILESET: u32 = 12;

const LC_SYMTAB: u32 = 0x2;
const LC_UNIXTHREAD: u32 = 0x5;
const LC_DYSYMTAB: u32 = 0xb;
const LC_LOAD_DYLIB: u32 = 0xc;
const LC_SEGMENT_64: u32 = 0x19;
const LC_UUID: u32 = 0x1b;
const LC_LAZY_LOAD_DYLIB: u32 = 0x20;
const LC_DYLD_INFO: u32 = 0x22;
const LC_FUNCTION_STARTS: u32 = 0x26;
const LC_DATA_IN_CODE: u32 = 0x29;
const LC_REQ_DYLD: u32 = 0x8000_0000;
const LC_LOAD_WEAK_DYLIB: u32 = 0x18 | LC_REQ_DYLD;
const LC_REEXPORT_DYLIB: u32 = 0x1f | LC_REQ_DYLD;
const LC_DYLD_INFO_ONLY: u32 = 0x22 | LC_REQ_DYLD;
const LC_LOAD_UPWARD_DYLIB: u32 = 0x23 | LC_REQ_DYLD;
const LC_MAIN: u32 = 0x28 | LC_REQ_DYLD;
const LC_DYLD_EXPORTS_TRIE: u32 = 0x33 | LC_REQ_DYLD;
const LC_DYLD_CHAINED_FIXUPS: u32 = 0x34 | LC_REQ_DYLD;

const VM_PROT_READ: u32 = 1;
const VM_PROT_WRITE: u32 = 2;
const VM_PROT_EXECUTE: u32 = 4;
const SG_READ_ONLY: u32 = 0x10;

const S_ZEROFILL: u32 = 0x1;
const S_NON_LAZY_SYMBOL_POINTERS: u32 = 0x6;
const S_LAZY_SYMBOL_POINTERS: u32 = 0x7;
const S_SYMBOL_STUBS: u32 = 0x8;
const S_MOD_INIT_FUNC_POINTERS: u32 = 0x9;
const S_MOD_TERM_FUNC_POINTERS: u32 = 0xa;
const S_GB_ZEROFILL: u32 = 0xc;
const S_LAZY_DYLIB_SYMBOL_POINTERS: u32 = 0x10;
const S_THREAD_LOCAL_REGULAR: u32 = 0x11;
const S_THREAD_LOCAL_INIT_FUNCTION_POINTERS: u32 = 0x15;
const S_INIT_FUNC_OFFSETS: u32 = 0x16;
const S_ATTR_PURE_INSTRUCTIONS: u32 = 0x8000_0000;
const S_ATTR_SOME_INSTRUCTIONS: u32 = 0x0000_0400;

const N_STAB: u8 = 0xe0;
const N_PEXT: u8 = 0x10;
const N_TYPE: u8 = 0x0e;
const N_UNDF: u8 = 0x0;
const N_SECT: u8 = 0xe;
const N_EXT: u8 = 0x01;
const N_WEAK_REF: u16 = 0x40;
const N_WEAK_DEF: u16 = 0x80;

const INDIRECT_SYMBOL_LOCAL: u32 = 0x8000_0000;
const INDIRECT_SYMBOL_ABS: u32 = 0x4000_0000;

const EXPORT_KIND_MASK: u64 = 0x3;
const EXPORT_KIND_ABSOLUTE: u64 = 0x2;
const EXPORT_REEXPORT: u64 = 0x8;
const EXPORT_STUB_AND_RESOLVER: u64 = 0x10;

pub(crate) fn is_macho_magic(magic_le: u32) -> bool {
    matches!(magic_le, MH_MAGIC_64 | MH_MAGIC_32 | MH_CIGAM_64 | MH_CIGAM_32 | FAT_MAGIC_LE | FAT_MAGIC_64_LE)
}

/// The Mach-O being parsed: a window of the file.
#[derive(Clone, Copy)]
pub(crate) struct Slice<'d> {
    /// The slice bytes; every offset in the Mach-O indexes this.
    pub bytes: &'d [u8],
    /// Offset of the slice in the file.
    pub file_off: u64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Segment {
    pub vmaddr: u64,
    pub vmsize: u64,
    pub mapped: bool,
}

#[derive(Clone, Copy)]
struct Sect {
    addr: u64,
    size: u64,
    kind: u32,
    /// Index into the indirect symbol table (pointer and stub sections).
    reserved1: u32,
    /// Stub size (stub sections).
    reserved2: u32,
    code: bool,
}

/// A `linkedit_data_command`-style range, slice-relative.
#[derive(Clone, Copy, Default)]
pub(crate) struct Blob {
    pub off: u32,
    pub size: u32,
}

impl Blob {
    fn at(cmd: &[u8], o: usize) -> Blob {
        Blob { off: le32(cmd, o), size: le32(cmd, o + 4) }
    }

    pub(crate) fn bytes<'d>(self, slice: Slice<'d>) -> Option<&'d [u8]> {
        if self.size == 0 { None } else { read::slice(slice.bytes, self.off as u64, self.size as u64) }
    }
}

#[derive(Default)]
struct Commands {
    segments: Vec<Segment>,
    sections: Vec<Sect>,
    symtab: Option<(Blob, Blob)>,
    indirect: Blob,
    rebase: Blob,
    bind: Blob,
    lazy_bind: Blob,
    export_trie: Blob,
    chained_fixups: Blob,
    function_starts: Blob,
    data_in_code: Blob,
    entry_offset: Option<u64>,
    thread_pc: Option<u64>,
}

/// Bind state shared by the opcode streams and the chained fixups.
pub(crate) struct Libraries {
    names: Vec<Name>,
}

impl Libraries {
    /// Name of a dylib ordinal. Ordinals are 1-based; 0 and the negative ones (this image, the
    /// main executable, flat and weak lookup) name no library.
    pub(crate) fn name(&self, ordinal: i64) -> Name {
        ordinal
            .checked_sub(1)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.names.get(i))
            .copied()
            .unwrap_or(Name::EMPTY)
    }
}

type Parsed = Result<(), (&'static str, u64)>;

pub(crate) fn load(data: &[u8]) -> Result<Builder<'_>, LoadError> {
    let slice = select_slice(data)?;
    let malformed = |what, at| LoadError::Malformed { what, at };
    let unsupported = |found: String| LoadError::Unsupported { found };
    // The magic and CPU type decide what the file is before its size is questioned.
    let cpu = read::u32(slice.bytes, 4).unwrap_or(0);
    match read::u32(slice.bytes, 0) {
        Some(MH_MAGIC_64) => {}
        Some(MH_MAGIC_32) => return Err(unsupported(format!("32-bit Mach-O ({})", cpu_name(cpu)))),
        Some(MH_CIGAM_64 | MH_CIGAM_32) => return Err(unsupported("big-endian Mach-O".to_string())),
        _ => return Err(malformed("fat slice is not a Mach-O", slice.file_off)),
    }
    let header =
        read::slice(slice.bytes, 0, 32).ok_or(malformed("Mach-O header truncated", slice.file_off))?;
    let (cpu, filetype, ncmds, sizeofcmds) =
        (le32(header, 4), le32(header, 12), le32(header, 16), le32(header, 20));
    if cpu != CPU_TYPE_ARM64 {
        return Err(unsupported(format!("Mach-O 64-bit for {}", cpu_name(cpu))));
    }
    match filetype {
        MH_EXECUTE | MH_DYLIB | MH_DYLINKER | MH_BUNDLE => {}
        MH_OBJECT => {
            return Err(unsupported(
                "Mach-O arm64 relocatable object (MH_OBJECT), not a linked image".to_string(),
            ));
        }
        MH_DSYM => return Err(unsupported("Mach-O arm64 dSYM companion file (no code)".to_string())),
        MH_FILESET => return Err(unsupported("Mach-O arm64 kernel collection (MH_FILESET)".to_string())),
        other => return Err(unsupported(format!("Mach-O arm64 file of type {other}"))),
    }

    let mut b = Builder::new(data, Format::MachO, Arch::Aarch64, Abi::Darwin);
    let mut libraries = Libraries { names: Vec::new() };
    let cmds = load_commands(&mut b, slice, ncmds, sizeofcmds, &mut libraries)?;
    b.t.libraries.clone_from(&libraries.names);

    if cmds.chained_fixups.size != 0 {
        if let Err((what, at)) = macho_fixups::chained(&mut b, slice, cmds.chained_fixups, &libraries) {
            b.warn(Table::Relocations, what, at);
        }
    } else {
        if let Some(ops) = cmds.rebase.bytes(slice)
            && let Err((what, at)) = macho_fixups::rebase_opcodes(&mut b, &cmds.segments, ops)
        {
            b.warn(Table::Relocations, what, slice.file_off + cmds.rebase.off as u64 + at);
        }
        for (blob, lazy) in [(cmds.bind, false), (cmds.lazy_bind, true)] {
            if blob.size != 0
                && let Err((what, at)) =
                    macho_fixups::bind_opcodes(&mut b, slice, &cmds.segments, blob, lazy, &libraries)
            {
                b.warn(Table::Imports, what, slice.file_off + blob.off as u64 + at);
            }
        }
    }
    b.sort_pointer_slots();
    b.index_import_slots();

    // The sections of instructions, sorted: what tells a function symbol from a data symbol.
    let mut code: Vec<(u64, u64)> =
        cmds.sections.iter().filter(|s| s.code).map(|s| (s.addr, s.addr.saturating_add(s.size))).collect();
    code.sort_unstable();

    let symbols = cmds.symtab.map(|(syms, strs)| SymbolTable::new(slice, syms, strs));
    if let Some(symbols) = &symbols {
        load_symbols(&mut b, symbols, &code, cmds.export_trie.size == 0);
        let by_symbol = imports_from_indirect_symbols(&mut b, slice, symbols, &cmds, &libraries);
        load_stubs(&mut b, slice, &cmds, symbols, &by_symbol);
    }
    if let Some(trie) = cmds.export_trie.bytes(slice)
        && let Err((what, at)) = load_export_trie(&mut b, trie, &code)
    {
        b.warn(Table::Exports, what, slice.file_off + cmds.export_trie.off as u64 + at);
    }
    load_entries(&mut b, &cmds);
    if let Some(starts) = cmds.function_starts.bytes(slice) {
        load_function_starts(&mut b, starts);
    }
    if let Some(entries) = cmds.data_in_code.bytes(slice) {
        for entry in entries.as_chunks::<8>().0 {
            let kind = match le16(entry, 6) {
                2 => DataKind::JumpTable8,
                3 => DataKind::JumpTable16,
                4 => DataKind::JumpTable32,
                5 => DataKind::AbsJumpTable32,
                _ => DataKind::Data,
            };
            // The offset is from the Mach-O header, which is mapped at the image base.
            let va = b.t.image_base.wrapping_add(le32(entry, 0) as u64);
            b.data_in_code(va, le16(entry, 4) as u64, kind);
        }
    }
    Ok(b)
}

fn cpu_name(cpu: u32) -> String {
    let name = match cpu {
        7 => "i386",
        0x0100_0007 => "x86_64",
        12 => "arm",
        0x0100_000c => "arm64",
        0x0200_000c => "arm64_32",
        18 => "ppc",
        0x0100_0012 => "ppc64",
        other => return format!("cpu type {other:#x}"),
    };
    name.to_string()
}

/// Thin file: the whole file. Fat file: its first arm64 slice.
fn select_slice(data: &[u8]) -> Result<Slice<'_>, LoadError> {
    let magic = read::u32(data, 0).unwrap_or(0);
    if magic != FAT_MAGIC_LE && magic != FAT_MAGIC_64_LE {
        return Ok(Slice { bytes: data, file_off: 0 });
    }
    let wide = magic == FAT_MAGIC_64_LE;
    let count = read::u32_be(data, 4).unwrap_or(0);
    // A Java class file has the same magic followed by its version (>= 45) where a fat header
    // has its slice count; no real fat file has that many architectures.
    if count == 0 || count > 44 {
        return Err(LoadError::Unsupported {
            found: format!("Java class file, or a fat Mach-O claiming {count} architectures"),
        });
    }
    let arch_size = if wide { 32 } else { 20 };
    let mut found = Vec::new();
    for index in 0..count as u64 {
        let at = 8 + index * arch_size;
        let Some(cpu) = read::u32_be(data, at) else { break };
        let (off, size) = if wide {
            (read::u64_be(data, at + 8), read::u64_be(data, at + 16))
        } else {
            (read::u32_be(data, at + 8).map(u64::from), read::u32_be(data, at + 12).map(u64::from))
        };
        if cpu == CPU_TYPE_ARM64 {
            let (Some(off), Some(size)) = (off, size) else { break };
            // A slice cut short by the file is parsed as far as it goes.
            let bytes = read::tail(data, off)
                .ok_or(LoadError::Malformed { what: "fat slice outside the file", at })?;
            let len = usize::try_from(size).map_or(bytes.len(), |n| n.min(bytes.len()));
            return Ok(Slice { bytes: bytes.get(..len).unwrap_or(bytes), file_off: off });
        }
        found.push(cpu_name(cpu));
    }
    Err(LoadError::Unsupported { found: format!("fat Mach-O without an arm64 slice ({})", found.join(", ")) })
}

// ---- load commands -----------------------------------------------------------------------------

fn load_commands(
    b: &mut Builder<'_>,
    slice: Slice<'_>,
    ncmds: u32,
    sizeofcmds: u32,
    libraries: &mut Libraries,
) -> Result<Commands, LoadError> {
    let mut cmds = Commands::default();
    let mut raw = Vec::new();
    let mut header_segment: Option<u64> = None;
    let mut lowest: Option<u64> = None;
    let end = 32u64 + sizeofcmds as u64;
    let mut off = 32u64;
    for _ in 0..ncmds {
        let Some(head) = read::slice(slice.bytes, off, 8) else {
            b.warn(Table::Headers, "load commands truncated", slice.file_off + off);
            break;
        };
        let (cmd, size) = (le32(head, 0), le32(head, 4) as u64);
        let body = if size >= 8 && off + size <= end { read::slice(slice.bytes, off, size) } else { None };
        let Some(body) = body else {
            b.warn(Table::Headers, "load command leaves the command area", slice.file_off + off);
            break;
        };
        match cmd {
            LC_SEGMENT_64 if body.len() >= 72 => {
                let (vmaddr, vmsize, fileoff, filesize) =
                    (le64(body, 24), le64(body, 32), le64(body, 40), le64(body, 48));
                let (initprot, nsects, flags) = (le32(body, 60), le32(body, 64), le32(body, 68));
                let mut perm = Perm::NONE;
                for (bit, p) in
                    [(VM_PROT_READ, Perm::R), (VM_PROT_WRITE, Perm::W), (VM_PROT_EXECUTE, Perm::X)]
                {
                    if initprot & bit != 0 {
                        perm = perm.union(p);
                    }
                }
                if flags & SG_READ_ONLY != 0 && perm.writable() {
                    perm = perm.without(Perm::W).union(Perm::RELRO);
                }
                // `__PAGEZERO` reserves address space with no access: it is not memory.
                let mapped = initprot != 0 && vmsize != 0;
                cmds.segments.push(Segment { vmaddr, vmsize, mapped });
                if mapped {
                    // In a fat file the bytes after the slice belong to another architecture:
                    // a segment reaching past its slice is cut there. A slice that ends with
                    // the file needs no cut; its missing bytes read as truncated.
                    let mut file_size = filesize.min(vmsize);
                    let in_slice = (slice.bytes.len() as u64).saturating_sub(fileoff);
                    let slice_end = slice.file_off + slice.bytes.len() as u64;
                    if file_size > in_slice && slice_end < b.data.len() as u64 {
                        b.warn(Table::Mappings, "segment extends past its slice", slice.file_off + off);
                        file_size = in_slice;
                    }
                    raw.push(Mapping {
                        va: vmaddr,
                        mem_size: vmsize,
                        file_off: slice.file_off.saturating_add(fileoff),
                        file_size,
                        perm,
                    });
                    if fileoff == 0 && filesize != 0 && header_segment.is_none() {
                        header_segment = Some(vmaddr);
                    }
                    lowest = Some(lowest.map_or(vmaddr, |l: u64| l.min(vmaddr)));
                }
                let segment_name_off = slice.file_off + off + 8;
                if read::slice(body, 8, 8) == Some(b"__DWARF\0") {
                    b.t.debug.has_dwarf = true;
                }
                let (sections, _) = read::records(body, 72, nsects as u64, 80);
                for (index, s) in sections.enumerate() {
                    let sect_off = slice.file_off + off + 72 + (index as u64) * 80;
                    load_section(b, slice, &mut cmds, s, sect_off, segment_name_off, perm);
                }
            }
            LC_SYMTAB if body.len() >= 24 => {
                // symoff, nsyms (16 bytes each), then stroff, strsize.
                let symbols = Blob { off: le32(body, 8), size: le32(body, 12).saturating_mul(16) };
                cmds.symtab = Some((symbols, Blob::at(body, 16)));
            }
            LC_DYSYMTAB if body.len() >= 64 => {
                cmds.indirect = Blob { off: le32(body, 56), size: le32(body, 60).saturating_mul(4) };
            }
            LC_DYLD_INFO | LC_DYLD_INFO_ONLY if body.len() >= 48 => {
                cmds.rebase = Blob::at(body, 8);
                cmds.bind = Blob::at(body, 16);
                cmds.lazy_bind = Blob::at(body, 32);
                cmds.export_trie = Blob::at(body, 40);
            }
            LC_DYLD_EXPORTS_TRIE if body.len() >= 16 => cmds.export_trie = Blob::at(body, 8),
            LC_DYLD_CHAINED_FIXUPS if body.len() >= 16 => cmds.chained_fixups = Blob::at(body, 8),
            LC_FUNCTION_STARTS if body.len() >= 16 => cmds.function_starts = Blob::at(body, 8),
            LC_DATA_IN_CODE if body.len() >= 16 => cmds.data_in_code = Blob::at(body, 8),
            LC_MAIN if body.len() >= 16 => cmds.entry_offset = Some(le64(body, 8)),
            // ARM_THREAD_STATE64: x0..x28, fp, lr, sp, then pc, after the flavour and count words.
            LC_UNIXTHREAD if body.len() >= 16 + 33 * 8 => cmds.thread_pc = Some(le64(body, 16 + 32 * 8)),
            LC_UUID if body.len() >= 24 => b.t.debug.uuid = body.get(8..24).and_then(|u| u.try_into().ok()),
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB | LC_REEXPORT_DYLIB | LC_LAZY_LOAD_DYLIB
            | LC_LOAD_UPWARD_DYLIB
                if body.len() >= 24 =>
            {
                // The ordinal of a library is its position among these commands, so a library
                // whose name cannot be read still takes a place.
                let name_off = le32(body, 8) as u64;
                let file = slice.file_off + off;
                let name = b.cstr_in(file + name_off, file + size).unwrap_or(Name::EMPTY);
                libraries.names.push(name);
            }
            _ => {}
        }
        off += size;
    }
    if raw.is_empty() {
        return Err(LoadError::Malformed { what: "no mapped segment", at: slice.file_off });
    }
    b.t.image_base = header_segment.or(lowest).unwrap_or(0);
    b.set_mappings(raw);
    Ok(cmds)
}

fn load_section(
    b: &mut Builder<'_>,
    slice: Slice<'_>,
    cmds: &mut Commands,
    s: &[u8],
    sect_off: u64,
    segment_name_off: u64,
    segment_perm: Perm,
) {
    let (addr, size, offset, flags) = (le64(s, 32), le64(s, 40), le32(s, 48), le32(s, 64));
    let kind = flags & 0xff;
    let zerofill = matches!(kind, S_ZEROFILL | S_GB_ZEROFILL);
    let code = flags & (S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS) != 0 || kind == S_SYMBOL_STUBS;
    let section_kind = if (S_THREAD_LOCAL_REGULAR..=S_THREAD_LOCAL_INIT_FUNCTION_POINTERS).contains(&kind) {
        SectionKind::Other
    } else if zerofill {
        SectionKind::Bss
    } else if code {
        SectionKind::Code
    } else if segment_perm.writable() || segment_perm.relro() {
        SectionKind::Data
    } else {
        SectionKind::ReadOnlyData
    };
    let (name, segment) = (b.fixed_name(sect_off, 16), b.fixed_name(segment_name_off, 16));
    b.t.sections.push(SectionRow {
        name,
        segment,
        va: addr,
        size,
        file_off: if zerofill { 0 } else { slice.file_off + offset as u64 },
        file_size: if zerofill { 0 } else { size },
        flags: flags as u64,
        kind: section_kind,
        perm: segment_perm,
        addressable: true,
    });
    cmds.sections.push(Sect { addr, size, kind, reserved1: le32(s, 68), reserved2: le32(s, 72), code });
}

// ---- symbols -----------------------------------------------------------------------------------

struct SymbolTable<'d> {
    symbols: &'d [u8],
    /// File range of the string table.
    strings: (u64, u64),
}

struct Nlist {
    strx: u32,
    kind: u8,
    desc: u16,
    value: u64,
}

impl<'d> SymbolTable<'d> {
    fn new(slice: Slice<'d>, symbols: Blob, strings: Blob) -> SymbolTable<'d> {
        let (records, _) = read::table(slice.bytes, symbols.off as u64, symbols.size as u64 / 16, 16);
        let start = slice.file_off + strings.off as u64;
        let end = (start + strings.size as u64).min(slice.file_off + slice.bytes.len() as u64);
        SymbolTable { symbols: records, strings: (start, end) }
    }

    fn get(&self, index: u32) -> Option<Nlist> {
        read::slice(self.symbols, index as u64 * 16, 16).map(Nlist::parse)
    }

    fn name(&self, b: &mut Builder<'_>, strx: u32) -> Option<Name> {
        b.cstr_in(self.strings.0 + strx as u64, self.strings.1)
    }
}

impl Nlist {
    fn parse(rec: &[u8]) -> Nlist {
        Nlist { strx: le32(rec, 0), kind: rec[4], desc: le16(rec, 6), value: le64(rec, 8) }
    }

    fn is_undefined(&self) -> bool {
        self.kind & N_STAB == 0 && self.kind & N_TYPE == N_UNDF
    }

    /// Two-level namespace library ordinal of an undefined symbol.
    fn library_ordinal(&self) -> i64 {
        match (self.desc >> 8) as u8 {
            0xfd..=0xff => 0, // weak, flat and main-executable lookup: no library
            ordinal => ordinal as i64,
        }
    }
}

fn load_symbols(b: &mut Builder<'_>, table: &SymbolTable<'_>, code: &[(u64, u64)], export: bool) {
    b.t.symbols.reserve(table.symbols.len() / 16);
    let mut bad_names = 0u32;
    for rec in table.symbols.as_chunks::<16>().0 {
        let sym = Nlist::parse(rec);
        // Debug (stab) entries, undefined, absolute and indirect symbols have no address here.
        if sym.kind & N_STAB != 0 || sym.kind & N_TYPE != N_SECT {
            continue;
        }
        let Some(name) = table.name(b, sym.strx) else {
            bad_names += 1;
            continue;
        };
        if name.is_empty() {
            continue;
        }
        // Mach-O symbols are untyped: a symbol is a function when it lies in a section of
        // instructions. The address decides, not the section number: the linker gives
        // `__mh_execute_header` the number of `__text` although it names the header.
        let kind = if in_code(code, sym.value) { SymbolKind::Function } else { SymbolKind::Object };
        let external = sym.kind & N_EXT != 0 && sym.kind & N_PEXT == 0;
        let binding = match (external, sym.desc & N_WEAK_DEF != 0) {
            (false, _) => Binding::Local,
            (true, true) => Binding::Weak,
            (true, false) => Binding::Global,
        };
        b.t.symbols.push(SymbolRow {
            va: sym.value,
            size: 0,
            name,
            kind,
            binding,
            source: SymbolSource::MachoSymtab,
        });
        if export && external {
            b.t.exports.push(ExportRow { name, forwarder: None, va: sym.value, ordinal: NO_INDEX, kind });
        }
    }
    if bad_names > 0 {
        b.warn(Table::Symbols, "symbols with names outside the string table skipped", table.strings.0);
    }
}

// ---- imports through the indirect symbol table --------------------------------------------------

/// Adds an import for every symbol-pointer entry that the bind information did not cover, and
/// returns `(symbol index, import index)` for all pointer entries, sorted, so stubs can be matched
/// to imports by symbol.
fn imports_from_indirect_symbols(
    b: &mut Builder<'_>,
    slice: Slice<'_>,
    symbols: &SymbolTable<'_>,
    cmds: &Commands,
    libraries: &Libraries,
) -> Vec<(u32, u32)> {
    let mut by_symbol = Vec::new();
    let Some(indirect) = cmds.indirect.bytes(slice) else { return by_symbol };
    let pointer_kinds = [S_NON_LAZY_SYMBOL_POINTERS, S_LAZY_SYMBOL_POINTERS, S_LAZY_DYLIB_SYMBOL_POINTERS];
    for sect in cmds.sections.iter().filter(|s| pointer_kinds.contains(&s.kind)) {
        let (entries, _) = read::records(indirect, sect.reserved1 as u64 * 4, sect.size / 8, 4);
        for (i, entry) in entries.enumerate() {
            let symbol = le32(entry, 0);
            if symbol & (INDIRECT_SYMBOL_LOCAL | INDIRECT_SYMBOL_ABS) != 0 {
                continue; // a pointer to a local symbol: rebased, not bound
            }
            let slot = sect.addr.wrapping_add(i as u64 * 8);
            if let Some(import) = b.t.import_index_by_slot(slot) {
                by_symbol.push((symbol, import));
                continue;
            }
            let Some(sym) = symbols.get(symbol).filter(Nlist::is_undefined) else { continue };
            let Some(name) = symbols.name(b, sym.strx) else { continue };
            let mut row = ImportRow::new(libraries.name(sym.library_ordinal()), name, slot);
            if sym.desc & N_WEAK_REF != 0 {
                row.flags |= IMPORT_WEAK;
            }
            by_symbol.push((symbol, b.t.imports.len() as u32));
            b.t.imports.push(row);
        }
    }
    b.index_import_slots();
    by_symbol.sort_unstable();
    by_symbol.dedup_by_key(|&mut (symbol, _)| symbol);
    by_symbol
}

/// The slot an arm64 stub loads its target from: `adrp xN, page; ldr x16, [xN, #off]` or
/// `adrp xN, page; add xN, xN, #off; ldr x16, [xN]` (the arm64e authenticated form).
fn stub_slot(stub: &[u8], stub_va: u64) -> Option<u64> {
    let insn = |i: usize| read::u32(stub, i as u64 * 4);
    let adrp = insn(0)?;
    if adrp & 0x9f00_0000 != 0x9000_0000 {
        return None;
    }
    let reg = adrp & 0x1f;
    let imm21 = (((adrp >> 5) & 0x7_ffff) << 2) | ((adrp >> 29) & 3);
    let page_delta = (((imm21 << 11) as i32) >> 11) as i64 * 4096;
    let mut addr = (stub_va & !0xfff).wrapping_add(page_delta as u64);
    let mut next = insn(1)?;
    if next & 0xffc0_0000 == 0x9100_0000 && next & 0x1f == reg && (next >> 5) & 0x1f == reg {
        addr = addr.wrapping_add(((next >> 10) & 0xfff) as u64);
        next = insn(2)?;
    }
    // ldr x?, [xN, #imm12 * 8]
    if next & 0xffc0_0000 == 0xf940_0000 && (next >> 5) & 0x1f == reg {
        return Some(addr.wrapping_add((((next >> 10) & 0xfff) * 8) as u64));
    }
    None
}

/// Gives every entry of the stub sections its import.
///
/// The code of a stub says which slot it jumps through; the indirect symbol table says which
/// symbol the linker made it for. A stub for an undefined symbol is matched to the import bound
/// to that slot (or, failing that, to that symbol). A stub for a symbol the image defines itself
/// (a weak definition such as `operator new`, which another image may override) has no bind: it
/// gets an import that names the local definition.
fn load_stubs(
    b: &mut Builder<'_>,
    slice: Slice<'_>,
    cmds: &Commands,
    symbols: &SymbolTable<'_>,
    by_symbol: &[(u32, u32)],
) {
    let indirect = cmds.indirect.bytes(slice).unwrap_or(&[]);
    let mut unmatched = 0u32;
    for sect in cmds.sections.iter().filter(|s| s.kind == S_SYMBOL_STUBS && s.reserved2 != 0) {
        let stub_size = sect.reserved2 as u64;
        let Some(bytes) = b.t.map.tail(b.data, sect.addr) else { continue };
        let len = usize::try_from(sect.size).map_or(bytes.len(), |n| n.min(bytes.len()));
        for (i, stub) in bytes.get(..len).unwrap_or(bytes).chunks_exact(stub_size as usize).enumerate() {
            let stub_va = sect.addr.wrapping_add(i as u64 * stub_size);
            let slot = stub_slot(stub, stub_va);
            let symbol = read::u32(indirect, (sect.reserved1 as u64 + i as u64) * 4)
                .filter(|s| s & (INDIRECT_SYMBOL_LOCAL | INDIRECT_SYMBOL_ABS) == 0);
            let by_code = slot.and_then(|slot| b.t.import_index_by_slot(slot));
            let import = by_code.or_else(|| {
                let at = by_symbol.binary_search_by_key(&symbol?, |&(s, _)| s).ok()?;
                by_symbol.get(at).map(|&(_, import)| import)
            });
            let import = import.or_else(|| {
                let sym =
                    symbols.get(symbol?).filter(|s| s.kind & N_STAB == 0 && s.kind & N_TYPE == N_SECT)?;
                let mut row = ImportRow::new(Name::EMPTY, symbols.name(b, sym.strx)?, slot?);
                row.defined_at = sym.value;
                b.t.imports.push(row);
                u32::try_from(b.t.imports.len() - 1).ok()
            });
            match import {
                Some(import) => b.stub(stub_va, import),
                None => unmatched += 1,
            }
        }
    }
    if unmatched > 0 {
        b.warn(Table::Imports, "stubs that match no import", 0);
    }
}

// ---- exports -----------------------------------------------------------------------------------

/// Walks the export trie. Export names are spread over the edges of the trie, so they are the one
/// kind of name that has to be assembled (into the arena) instead of referenced.
fn load_export_trie(b: &mut Builder<'_>, trie: &[u8], code: &[(u64, u64)]) -> Parsed {
    // A node is expanded once: a real trie is a tree, and this bounds a crafted graph.
    let mut visited = vec![false; trie.len()];
    let mut prefix: Vec<u8> = Vec::new();
    // (node offset, prefix length to restore, edge label)
    let mut stack: Vec<(usize, usize, &[u8])> = vec![(0, 0, &[])];
    let name_budget = trie.len().saturating_mul(256).min(1 << 30);
    let mut name_bytes = 0usize;
    while let Some((node, prefix_len, edge)) = stack.pop() {
        match visited.get_mut(node) {
            Some(seen) if !*seen => *seen = true,
            _ => return Err(("export trie node revisited or out of range", node as u64)),
        }
        prefix.truncate(prefix_len);
        prefix.extend_from_slice(edge);
        let mut c = Cursor::at(trie, node);
        let terminal_size = c.uleb().ok_or(("export trie truncated", node as u64))?;
        let children_at =
            c.pos().checked_add(terminal_size as usize).ok_or(("export trie truncated", node as u64))?;
        if terminal_size != 0 {
            name_bytes += prefix.len();
            if name_bytes > name_budget {
                return Err(("export names exceed the size the trie can encode", node as u64));
            }
            let name = b.arena_name(&String::from_utf8_lossy(&prefix));
            export_terminal(b, &mut c, name, code).ok_or(("export trie entry truncated", node as u64))?;
        }
        let mut c = Cursor::at(trie, children_at);
        let count = c.u8().ok_or(("export trie truncated", node as u64))?;
        let first_child = stack.len();
        for _ in 0..count {
            let label = c.cstr().ok_or(("export trie edge truncated", node as u64))?;
            let child = c.uleb().ok_or(("export trie edge truncated", node as u64))?;
            stack.push((usize::try_from(child).unwrap_or(usize::MAX), prefix.len(), label));
        }
        // Popping must visit children in file order.
        if let Some(children) = stack.get_mut(first_child..) {
            children.reverse();
        }
    }
    Ok(())
}

/// Whether `va` is inside one of the sorted, disjoint code-section ranges.
fn in_code(code: &[(u64, u64)], va: u64) -> bool {
    let i = code.partition_point(|&(start, _)| start <= va);
    i.checked_sub(1).and_then(|i| code.get(i)).is_some_and(|&(_, end)| va < end)
}

fn export_terminal(b: &mut Builder<'_>, c: &mut Cursor<'_>, name: Name, code: &[(u64, u64)]) -> Option<()> {
    let flags = c.uleb()?;
    if flags & EXPORT_REEXPORT != 0 {
        c.uleb()?; // library ordinal
        // An empty import name means "the same name".
        let imported = c.cstr()?;
        let forwarder =
            if imported.is_empty() { name } else { b.arena_name(&String::from_utf8_lossy(imported)) };
        b.t.exports.push(ExportRow {
            name,
            forwarder: Some(forwarder),
            va: NO_ADDR,
            ordinal: NO_INDEX,
            kind: SymbolKind::Other,
        });
        return Some(());
    }
    let offset = c.uleb()?;
    if flags & EXPORT_STUB_AND_RESOLVER != 0 {
        c.uleb()?;
    }
    if flags & EXPORT_KIND_MASK == EXPORT_KIND_ABSOLUTE {
        return Some(()); // a constant, not an address
    }
    let va = b.t.image_base.wrapping_add(offset);
    let kind = if in_code(code, va) { SymbolKind::Function } else { SymbolKind::Object };
    b.t.exports.push(ExportRow { name, forwarder: None, va, ordinal: NO_INDEX, kind });
    Some(())
}

// ---- entry points and function starts ----------------------------------------------------------

fn load_entries(b: &mut Builder<'_>, cmds: &Commands) {
    let main = cmds.entry_offset.map(|off| b.t.image_base.wrapping_add(off)).or(cmds.thread_pc);
    if let Some(va) = main {
        if b.t.map.is_executable(va) {
            b.entry(va, EntryKind::Main);
        } else {
            b.warn(Table::Entries, "entry point is not in executable memory", va);
        }
    }
    for sect in &cmds.sections {
        let (kind, width) = match sect.kind {
            S_MOD_INIT_FUNC_POINTERS => (EntryKind::InitArray, 8),
            S_MOD_TERM_FUNC_POINTERS => (EntryKind::FiniArray, 8),
            S_INIT_FUNC_OFFSETS => (EntryKind::InitArray, 4),
            _ => continue,
        };
        for i in 0..(sect.size / width).min(b.max_pointers()) {
            let at = sect.addr.wrapping_add(i * width);
            let target = if width == 8 {
                b.va_pointer(at)
            } else {
                // 32-bit offsets from the image base.
                b.va_u32(at).map(|off| b.t.image_base.wrapping_add(off as u64))
            };
            let Some(target) = target else {
                b.warn(Table::Entries, "initialiser section outside the image", at);
                break;
            };
            if b.t.map.is_executable(target) {
                b.entry(target, kind);
            }
        }
    }
}

/// `LC_FUNCTION_STARTS`: ULEB128 deltas, the first from the image base, ended by a zero.
fn load_function_starts(b: &mut Builder<'_>, starts: &[u8]) {
    let mut c = Cursor::new(starts);
    let mut va = b.t.image_base;
    let mut outside = 0u32;
    b.t.hints.reserve(starts.len());
    while let Some(delta) = c.uleb() {
        if delta == 0 {
            break;
        }
        va = va.wrapping_add(delta);
        if b.t.map.is_executable(va) {
            b.hint(va, 0, HintSource::FunctionStarts, HintFlags::NONE);
        } else {
            outside += 1;
        }
    }
    if outside > 0 {
        b.warn(Table::FunctionStarts, "function starts outside executable memory skipped", 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(insns: &[u32]) -> Vec<u8> {
        insns.iter().flat_map(|i| i.to_le_bytes()).collect()
    }

    #[test]
    fn stub_slots_are_decoded_from_the_stub_code() {
        // adrp x16, +3 pages; ldr x16, [x16, #0x18]; br x16
        let stub = words(&[0x9000_0010 | 3 << 29, 0xf940_0210 | 3 << 10, 0xd61f_0200]);
        assert_eq!(stub_slot(&stub, 0x1_0000_1ff4), Some(0x1_0000_4018));
        // A negative page delta: adrp x16, -1 page (immhi and immlo all ones).
        let stub = words(&[0x9000_0010 | 3 << 29 | 0x7_ffff << 5, 0xf940_0210, 0xd61f_0200]);
        assert_eq!(stub_slot(&stub, 0x1_0000_8008), Some(0x1_0000_7000));
        // arm64e: adrp x17, +1 page; add x17, x17, #0x28; ldr x16, [x17]; braa x16, x17
        let stub = words(&[0x9000_0011 | 1 << 29, 0x9100_0231 | 0x28 << 10, 0xf940_0230, 0xd71f_0a11]);
        assert_eq!(stub_slot(&stub, 0x1_0000_2000), Some(0x1_0000_3028));
        // The load must go through the register adrp set, and a branch is not a stub.
        let stub = words(&[0x9000_0010, 0xf940_0230, 0xd61f_0200]);
        assert_eq!(stub_slot(&stub, 0x1000), None);
        assert_eq!(stub_slot(&words(&[0x1400_0010, 0xf940_0210, 0xd61f_0200]), 0x1000), None);
        assert_eq!(stub_slot(&words(&[0x9000_0010]), 0x1000), None);
        assert_eq!(stub_slot(&[], 0x1000), None);
    }

    #[test]
    fn code_ranges_and_library_ordinals() {
        let code = [(0x1000, 0x2000), (0x3000, 0x3010)];
        for (va, expected) in
            [(0xfff, false), (0x1000, true), (0x1fff, true), (0x2000, false), (0x3008, true), (0x3010, false)]
        {
            assert_eq!(in_code(&code, va), expected, "{va:#x}");
        }
        assert!(!in_code(&[], 0x1000));

        let libraries = Libraries { names: vec![Name::EMPTY; 2] };
        let named = |ordinal| libraries.names.len() as i64 >= ordinal && ordinal >= 1;
        // Ordinal 0 is the image itself; negative ordinals are the special lookups.
        for ordinal in [-3, -2, -1, 0, 3, i64::MIN, i64::MAX] {
            assert!(!named(ordinal));
            assert!(libraries.name(ordinal).is_empty());
        }
        assert!(is_macho_magic(0xfeed_facf) && is_macho_magic(0xbeba_feca) && !is_macho_magic(0x464c_457f));
    }
}
