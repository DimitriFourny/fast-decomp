//! Program databases (PDB 7, the MSF 7.00 container): only the streams that give names.
//!
//! Read: the PDB information stream (GUID and age, to match the image's CodeView record), the
//! DBI stream (module list, the section headers' stream, and whether the image was
//! post-processed with OMAP address maps, which is refused), the symbol record stream (public
//! symbols `S_PUB32`, global and static data `S_GDATA32`/`S_LDATA32`), each module's symbol
//! stream (procedures `S_GPROC32`/`S_LPROC32` and their `_ID` forms, their parameters from
//! `S_LOCAL` records flagged as parameters, nested scopes and inline sites skipped), and the
//! TPI and IPI type streams for procedure types (parameter count and type names).
//!
//! Every offset and count read from the file is checked; a stream is at most the file's size,
//! and all the streams read together at most [`COPY_BUDGET`] times it (a malformed directory
//! can name one block many times).

use crate::debug::{DebugData, DebugFunction, DebugInfo, DebugParam, DebugSource, ParamClass};

const MAGIC: &[u8; 32] = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0";

/// Why a PDB cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdbError {
    /// Not an MSF 7.00 file.
    NotPdb,
    Malformed(&'static str),
    /// Addresses would need OMAP translation (a post-processed image).
    Omap,
}

impl std::fmt::Display for PdbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PdbError::NotPdb => f.write_str("not a PDB (MSF 7.00) file"),
            PdbError::Malformed(what) => write!(f, "malformed PDB: {what}"),
            PdbError::Omap => f.write_str("the PDB maps addresses through OMAP tables, which are not read"),
        }
    }
}

/// What identifies a PDB: the GUID and age its information stream holds, and the age of its
/// DBI stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdbIdentity {
    pub guid: [u8; 16],
    /// The information stream's age. Tools that rewrite a PDB after the link (the symbol
    /// server's processing, `pdbcopy`) increase it.
    pub age: u32,
    /// The DBI stream's age (`None` without a DBI stream): the linker writes the age of the
    /// image's CodeView record here, and rewriting the PDB keeps it.
    pub dbi_age: Option<u32>,
}

impl PdbIdentity {
    /// Whether this PDB is the one a CodeView record names: the same GUID, and the record's
    /// age equals the DBI stream's (the information stream's when there is no DBI stream).
    /// That is what Microsoft's debuggers accept: a PDB from the symbol server has a larger
    /// information-stream age than its image (`vcruntime140.amd64.pdb`: 7 for 1).
    pub fn matches(&self, guid: &[u8; 16], age: u32) -> bool {
        self.guid == *guid && self.dbi_age.unwrap_or(self.age) == age
    }
}

/// A GUID as Windows writes it, `8D2E8E50-715B-4CD5-9013-5D99E9EB7109`, from its 16 bytes in
/// file order (a CodeView record, a PDB information stream): the first three fields are
/// little-endian.
pub fn guid_text(guid: &[u8; 16]) -> String {
    use std::fmt::Write as _;
    let g = guid;
    let mut out = String::with_capacity(36);
    let _ = write!(
        out,
        "{:08X}-{:04X}-{:04X}-",
        u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
        u16::from_le_bytes([g[4], g[5]]),
        u16::from_le_bytes([g[6], g[7]])
    );
    for (i, b) in g[8..].iter().enumerate() {
        if i == 2 {
            out.push('-');
        }
        let _ = write!(out, "{b:02X}");
    }
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    fn at(data: &'a [u8], pos: usize) -> Reader<'a> {
        Reader { data, pos }
    }

    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let b = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(b)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.bytes(n).map(|_| ())
    }

    /// A NUL-terminated string (cut at its first invalid UTF-8 byte).
    fn cstr(&mut self) -> Option<&'a str> {
        let rest = self.data.get(self.pos..)?;
        let len = rest.iter().position(|&b| b == 0)?;
        self.pos += len + 1;
        Some(utf8_prefix(&rest[..len]))
    }

    /// A CodeView numeric leaf (a value below 0x8000, or a kind and a value).
    fn numeric(&mut self) -> Option<u64> {
        let v = self.u16()?;
        if v < 0x8000 {
            return Some(u64::from(v));
        }
        Some(match v {
            0x8000 => u64::from(self.u8()?),
            0x8001 | 0x8002 => u64::from(self.u16()?),
            0x8003 | 0x8004 => u64::from(self.u32()?),
            0x8009 | 0x800a => {
                let lo = self.u32()?;
                let hi = self.u32()?;
                (u64::from(hi) << 32) | u64::from(lo)
            }
            _ => return None,
        })
    }
}

fn utf8_prefix(bytes: &[u8]) -> &str {
    match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or(""),
    }
}

/// The bytes copied out of a PDB's blocks, at most, as a multiple of its size.
pub const COPY_BUDGET: usize = 4;

/// The MSF container: block size and every stream's block list.
struct Msf<'a> {
    data: &'a [u8],
    /// Bytes that may still be copied out of blocks.
    budget: std::cell::Cell<usize>,
    block_size: usize,
    /// Per stream: its size and the range of its blocks in `blocks`.
    streams: Vec<(usize, usize, usize)>,
    blocks: Vec<u32>,
}

impl<'a> Msf<'a> {
    fn open(data: &'a [u8]) -> Result<Msf<'a>, PdbError> {
        if !data.starts_with(MAGIC) {
            return Err(PdbError::NotPdb);
        }
        let mut r = Reader::at(data, MAGIC.len());
        let bad = PdbError::Malformed("superblock");
        let block_size = r.u32().ok_or(bad.clone())? as usize;
        let _free_map = r.u32().ok_or(bad.clone())?;
        let num_blocks = r.u32().ok_or(bad.clone())? as usize;
        let dir_bytes = r.u32().ok_or(bad.clone())? as usize;
        let _unknown = r.u32().ok_or(bad.clone())?;
        let block_map = r.u32().ok_or(bad.clone())? as usize;
        if !matches!(block_size, 512 | 1024 | 2048 | 4096)
            || num_blocks.saturating_mul(block_size) > data.len()
        {
            return Err(bad);
        }
        if dir_bytes > data.len() {
            return Err(PdbError::Malformed("stream directory size"));
        }
        let block = |index: usize| -> Option<&'a [u8]> {
            if index >= num_blocks {
                return None;
            }
            data.get(index * block_size..(index + 1) * block_size)
        };
        // The directory's blocks are listed in the block at `block_map`.
        let dir_blocks = dir_bytes.div_ceil(block_size);
        let map = block(block_map).ok_or(PdbError::Malformed("block map"))?;
        if dir_blocks * 4 > map.len() {
            return Err(PdbError::Malformed("stream directory too large"));
        }
        let mut directory = Vec::with_capacity(dir_bytes);
        for i in 0..dir_blocks {
            let index = u32::from_le_bytes([map[4 * i], map[4 * i + 1], map[4 * i + 2], map[4 * i + 3]]);
            directory.extend_from_slice(block(index as usize).ok_or(PdbError::Malformed("directory block"))?);
        }
        directory.truncate(dir_bytes);
        let mut r = Reader::new(&directory);
        let bad = PdbError::Malformed("stream directory");
        let count = r.u32().ok_or(bad.clone())? as usize;
        if count > dir_bytes / 4 {
            return Err(bad);
        }
        let mut sizes = Vec::with_capacity(count);
        for _ in 0..count {
            let size = r.u32().ok_or(bad.clone())?;
            sizes.push(if size == u32::MAX { 0 } else { size as usize });
        }
        let mut streams = Vec::with_capacity(count);
        let mut blocks = Vec::new();
        for size in sizes {
            let n = size.div_ceil(block_size);
            if size > data.len() || n > dir_bytes / 4 {
                return Err(bad);
            }
            let start = blocks.len();
            for _ in 0..n {
                let b = r.u32().ok_or(bad.clone())?;
                if b as usize >= num_blocks {
                    return Err(PdbError::Malformed("stream block"));
                }
                blocks.push(b);
            }
            streams.push((size, start, n));
        }
        let budget = std::cell::Cell::new(data.len().saturating_mul(COPY_BUDGET));
        Ok(Msf { data, budget, block_size, streams, blocks })
    }

    /// The bytes of stream `index` (`None` if it does not exist or is empty).
    fn stream(&self, index: usize) -> Option<Vec<u8>> {
        let &(size, start, n) = self.streams.get(index)?;
        if size == 0 || size > self.budget.get() {
            return None;
        }
        self.budget.set(self.budget.get() - size);
        let mut out = Vec::with_capacity(size);
        for &b in self.blocks.get(start..start + n)? {
            let at = b as usize * self.block_size;
            out.extend_from_slice(self.data.get(at..at + self.block_size)?);
        }
        out.truncate(size);
        Some(out)
    }
}

/// The GUID and ages of a PDB.
pub fn identity(data: &[u8]) -> Result<PdbIdentity, PdbError> {
    let msf = Msf::open(data)?;
    let (guid, age) = read_info(&msf)?;
    // The DBI header: signature, version, age.
    let dbi_age = msf.stream(3).and_then(|dbi| Reader::at(&dbi, 8).u32());
    Ok(PdbIdentity { guid, age, dbi_age })
}

/// The GUID and age of the information stream.
fn read_info(msf: &Msf<'_>) -> Result<([u8; 16], u32), PdbError> {
    let info = msf.stream(1).ok_or(PdbError::Malformed("no information stream"))?;
    let mut r = Reader::new(&info);
    let bad = PdbError::Malformed("information stream");
    let _version = r.u32().ok_or(bad.clone())?;
    let _signature = r.u32().ok_or(bad.clone())?;
    let age = r.u32().ok_or(bad.clone())?;
    let guid: [u8; 16] = r.bytes(16).and_then(|b| b.try_into().ok()).ok_or(bad)?;
    Ok((guid, age))
}

// Symbol record kinds.
const S_END: u16 = 0x0006;
const S_THUNK32: u16 = 0x1102;
const S_BLOCK32: u16 = 0x1103;
const S_LDATA32: u16 = 0x110c;
const S_GDATA32: u16 = 0x110d;
const S_PUB32: u16 = 0x110e;
const S_LPROC32: u16 = 0x110f;
const S_GPROC32: u16 = 0x1110;
const S_SEPCODE: u16 = 0x1132;
const S_LOCAL: u16 = 0x113e;
const S_LPROC32_ID: u16 = 0x1146;
const S_GPROC32_ID: u16 = 0x1147;
const S_PROC_ID_END: u16 = 0x114f;
const S_INLINESITE: u16 = 0x114d;
const S_INLINESITE_END: u16 = 0x114e;
const S_INLINESITE2: u16 = 0x115d;

/// `S_PUB32` flags: code, function.
const PUB_CODE: u32 = 1;
const PUB_FUNCTION: u32 = 2;
/// `S_LOCAL` flag: the local is a parameter.
const LOCAL_PARAM: u16 = 1;

/// The records of a symbol stream: (kind, record data without its length and kind).
fn records(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let mut r = Reader::at(data, pos);
        let len = r.u16()? as usize;
        if len < 2 {
            return None;
        }
        let kind = r.u16()?;
        let body = r.bytes(len - 2)?;
        pos = r.pos;
        Some((kind, body))
    })
}

/// A type stream (TPI or IPI): record offsets by type index.
struct Types {
    data: Vec<u8>,
    first: u32,
    offsets: Vec<u32>,
}

impl Types {
    fn read(stream: Option<Vec<u8>>) -> Option<Types> {
        let data = stream?;
        let mut r = Reader::new(&data);
        let _version = r.u32()?;
        let header = r.u32()? as usize;
        let first = r.u32()?;
        let end = r.u32()?;
        let bytes = r.u32()? as usize;
        let records = data.get(header..header.checked_add(bytes)?)?;
        let mut offsets = Vec::with_capacity(end.saturating_sub(first).min((bytes / 4) as u32) as usize);
        let mut pos = 0usize;
        while pos + 4 <= records.len() {
            offsets.push((header + pos) as u32);
            let len = u16::from_le_bytes([records[pos], records[pos + 1]]) as usize;
            if len < 2 {
                break;
            }
            pos += 2 + len;
        }
        Some(Types { data, first, offsets })
    }

    /// The kind and data of type `index`.
    fn get(&self, index: u32) -> Option<(u16, &[u8])> {
        let i = index.checked_sub(self.first)? as usize;
        let at = *self.offsets.get(i)? as usize;
        let mut r = Reader::at(&self.data, at);
        let len = r.u16()? as usize;
        let kind = r.u16()?;
        Some((kind, r.bytes(len.checked_sub(2)?)?))
    }
}

// Type record kinds.
const LF_MODIFIER: u16 = 0x1001;
const LF_POINTER: u16 = 0x1002;
const LF_PROCEDURE: u16 = 0x1008;
const LF_MFUNCTION: u16 = 0x1009;
const LF_ARGLIST: u16 = 0x1201;
const LF_ARRAY: u16 = 0x1503;
const LF_CLASS: u16 = 0x1504;
const LF_STRUCTURE: u16 = 0x1505;
const LF_UNION: u16 = 0x1506;
const LF_ENUM: u16 = 0x1507;
const LF_INTERFACE: u16 = 0x1519;
const LF_FUNC_ID: u16 = 0x1601;
const LF_MFUNC_ID: u16 = 0x1602;

/// The name of a simple (built-in) type index, and its class.
fn simple_type(index: u32) -> Option<(&'static str, ParamClass)> {
    Some(match index & 0xff {
        0x03 => ("void", ParamClass::Other),
        0x08 => ("HRESULT", ParamClass::Int),
        0x10 => ("signed char", ParamClass::Int),
        0x20 => ("unsigned char", ParamClass::Int),
        0x68 => ("int8_t", ParamClass::Int),
        0x69 => ("uint8_t", ParamClass::Int),
        0x70 => ("char", ParamClass::Int),
        0x71 => ("wchar_t", ParamClass::Int),
        0x7a => ("char16_t", ParamClass::Int),
        0x7b => ("char32_t", ParamClass::Int),
        0x7c => ("char8_t", ParamClass::Int),
        0x11 => ("short", ParamClass::Int),
        0x21 => ("unsigned short", ParamClass::Int),
        0x72 => ("int16_t", ParamClass::Int),
        0x73 => ("uint16_t", ParamClass::Int),
        0x12 => ("long", ParamClass::Int),
        0x22 => ("unsigned long", ParamClass::Int),
        0x74 => ("int", ParamClass::Int),
        0x75 => ("unsigned int", ParamClass::Int),
        0x13 => ("long long", ParamClass::Int),
        0x23 => ("unsigned long long", ParamClass::Int),
        0x76 => ("int64_t", ParamClass::Int),
        0x77 => ("uint64_t", ParamClass::Int),
        0x14 => ("__int128", ParamClass::Other),
        0x24 => ("unsigned __int128", ParamClass::Other),
        0x30 => ("bool", ParamClass::Int),
        0x40 => ("float", ParamClass::Float),
        0x41 => ("double", ParamClass::Float),
        0x42 => ("long double", ParamClass::Other),
        _ => return None,
    })
}

/// Type names as C text, bounded in depth and length.
struct TypeNames<'a> {
    tpi: Option<&'a Types>,
}

impl TypeNames<'_> {
    fn name(&self, index: u32, out: &mut String, depth: u32) -> ParamClass {
        if depth > 8 || out.len() > 200 {
            out.push('?');
            return ParamClass::Other;
        }
        if index < 0x1000 {
            let Some((name, class)) = simple_type(index) else {
                out.push('?');
                return ParamClass::Other;
            };
            out.push_str(name);
            // Modes 1..7: pointers of various sizes.
            if (index >> 8) & 0xf != 0 {
                out.push('*');
                return ParamClass::Int;
            }
            return class;
        }
        let Some((kind, data)) = self.tpi.and_then(|t| t.get(index)) else {
            out.push('?');
            return ParamClass::Other;
        };
        let mut r = Reader::new(data);
        match kind {
            LF_MODIFIER => {
                let Some(inner) = r.u32() else { return ParamClass::Other };
                let mods = r.u16().unwrap_or(0);
                let class = self.name(inner, out, depth + 1);
                if mods & 1 != 0 {
                    out.push_str(" const");
                }
                if mods & 2 != 0 {
                    out.push_str(" volatile");
                }
                class
            }
            LF_POINTER => {
                let Some(inner) = r.u32() else { return ParamClass::Other };
                let attrs = r.u32().unwrap_or(0);
                self.name(inner, out, depth + 1);
                out.push_str(match (attrs >> 5) & 7 {
                    1 => "&",
                    4 => "&&",
                    _ => "*",
                });
                ParamClass::Int
            }
            LF_CLASS | LF_STRUCTURE | LF_INTERFACE | LF_UNION | LF_ENUM => {
                let name = if kind == LF_ENUM {
                    r.skip(12).and_then(|_| r.cstr())
                } else if kind == LF_UNION {
                    r.skip(8).and_then(|_| r.numeric()).and_then(|_| r.cstr())
                } else {
                    r.skip(16).and_then(|_| r.numeric()).and_then(|_| r.cstr())
                };
                out.push_str(match kind {
                    LF_ENUM => "enum ",
                    LF_UNION => "union ",
                    _ => "struct ",
                });
                out.push_str(name.unwrap_or("?"));
                if kind == LF_ENUM { ParamClass::Int } else { ParamClass::Other }
            }
            LF_ARRAY => {
                let Some(elem) = r.u32() else { return ParamClass::Other };
                self.name(elem, out, depth + 1);
                out.push_str("[]");
                ParamClass::Other
            }
            LF_PROCEDURE | LF_MFUNCTION => {
                out.push_str("fn");
                ParamClass::Other
            }
            _ => {
                out.push('?');
                ParamClass::Other
            }
        }
    }

    /// A procedure type: return type, parameters (types only), variadic.
    fn procedure(&self, index: u32) -> Option<(String, Vec<DebugParam>, bool)> {
        let (kind, data) = self.tpi?.get(index)?;
        let mut r = Reader::new(data);
        let ret = r.u32()?;
        let arglist = match kind {
            LF_PROCEDURE => {
                r.skip(4)?;
                r.u32()?
            }
            LF_MFUNCTION => {
                r.skip(8 + 4)?;
                r.u32()?
            }
            _ => return None,
        };
        let mut ret_text = String::new();
        self.name(ret, &mut ret_text, 0);
        let (args_kind, args) = self.tpi?.get(arglist)?;
        if args_kind != LF_ARGLIST {
            return None;
        }
        let mut r = Reader::new(args);
        let count = r.u32()? as usize;
        if count > args.len() / 4 {
            return None;
        }
        let mut params = Vec::with_capacity(count);
        let mut variadic = false;
        for i in 0..count {
            let ty = r.u32()?;
            // A trailing "no type" entry is `...`.
            if ty == 0 && i + 1 == count {
                variadic = true;
                break;
            }
            let mut text = String::new();
            let class = self.name(ty, &mut text, 0);
            params.push(DebugParam { name: String::new(), ty: text, class });
        }
        Some((ret_text, params, variadic))
    }
}

/// Section number (1-based) and offset to an address.
struct Sections {
    rvas: Vec<u64>,
    image_base: u64,
}

impl Sections {
    fn va(&self, segment: u16, offset: u32) -> Option<u64> {
        let rva = self.rvas.get(usize::from(segment).checked_sub(1)?)?;
        Some(self.image_base + rva + u64::from(offset))
    }
}

/// Reads the names of a PDB. `image_base` is the image's preferred base; `section_rvas` the
/// RVAs of the image's sections in order, used when the PDB has no section headers stream.
pub fn read(
    data: &[u8],
    image_base: u64,
    section_rvas: &[u64],
) -> Result<(PdbIdentity, DebugInfo), PdbError> {
    let msf = Msf::open(data)?;
    let (guid, age) = read_info(&msf)?;
    let dbi = msf.stream(3).ok_or(PdbError::Malformed("no DBI stream"))?;
    let mut r = Reader::new(&dbi);
    let bad = PdbError::Malformed("DBI header");
    let _signature = r.u32().ok_or(bad.clone())?;
    let _version = r.u32().ok_or(bad.clone())?;
    let dbi_age = r.u32().ok_or(bad.clone())?;
    let identity = PdbIdentity { guid, age, dbi_age: Some(dbi_age) };
    let _globals = r.u16().ok_or(bad.clone())?;
    let _build = r.u16().ok_or(bad.clone())?;
    let _publics = r.u16().ok_or(bad.clone())?;
    let _dll = r.u16().ok_or(bad.clone())?;
    let symbol_stream = r.u16().ok_or(bad.clone())?;
    let _rebuild = r.u16().ok_or(bad.clone())?;
    let mut sizes = [0usize; 7];
    // Module info, section contributions, section map, source info, type server map, MFC
    // index (not a size), optional debug header, EC: in this file order below.
    let module_info = r.u32().ok_or(bad.clone())? as usize;
    sizes[0] = module_info;
    sizes[1] = r.u32().ok_or(bad.clone())? as usize;
    sizes[2] = r.u32().ok_or(bad.clone())? as usize;
    sizes[3] = r.u32().ok_or(bad.clone())? as usize;
    sizes[4] = r.u32().ok_or(bad.clone())? as usize;
    let _mfc = r.u32().ok_or(bad.clone())?;
    let optional = r.u32().ok_or(bad.clone())? as usize;
    let ec = r.u32().ok_or(bad.clone())? as usize;
    let header_end = 64usize;
    let modules = dbi
        .get(header_end..header_end.saturating_add(module_info))
        .ok_or(PdbError::Malformed("module info"))?;
    // Substreams follow the header in this order: modules, contributions, section map,
    // sources, type servers, EC, optional debug header.
    let optional_at = [sizes[0], sizes[1], sizes[2], sizes[3], sizes[4], ec]
        .iter()
        .try_fold(header_end, |at, &n| at.checked_add(n))
        .ok_or(PdbError::Malformed("DBI substream sizes"))?;
    let optional_header = dbi.get(optional_at..optional_at.saturating_add(optional)).unwrap_or(&[]);
    let debug_stream = |i: usize| -> Option<usize> {
        let b = optional_header.get(2 * i..2 * i + 2)?;
        let s = u16::from_le_bytes([b[0], b[1]]);
        (s != u16::MAX).then_some(usize::from(s))
    };
    let mut info = DebugInfo::new(DebugSource::Pdb);
    if debug_stream(4).and_then(|s| msf.stream(s)).is_some() {
        return Err(PdbError::Omap);
    }
    let rvas: Vec<u64> = match debug_stream(5).and_then(|s| msf.stream(s)) {
        Some(headers) => headers
            .as_chunks::<40>()
            .0
            .iter()
            .map(|h| u64::from(u32::from_le_bytes([h[12], h[13], h[14], h[15]])))
            .collect(),
        None => {
            info.notes
                .push("the PDB has no section headers stream: the image's sections are used".to_string());
            section_rvas.to_vec()
        }
    };
    let sections = Sections { rvas, image_base };
    let tpi = Types::read(msf.stream(2));
    let ipi = Types::read(msf.stream(4));
    let types = TypeNames { tpi: tpi.as_ref() };

    // Public and global symbols.
    if let Some(symbols) = msf.stream(usize::from(symbol_stream)) {
        for (kind, body) in records(&symbols) {
            let mut r = Reader::new(body);
            match kind {
                S_PUB32 => {
                    let (Some(flags), Some(offset), Some(segment), Some(name)) =
                        (r.u32(), r.u32(), r.u16(), r.cstr())
                    else {
                        continue;
                    };
                    let Some(va) = sections.va(segment, offset) else { continue };
                    if flags & (PUB_CODE | PUB_FUNCTION) != 0 {
                        info.functions.push(DebugFunction {
                            va,
                            name: name.to_string(),
                            ..DebugFunction::default()
                        });
                    } else {
                        info.data.push(DebugData { va, name: name.to_string() });
                    }
                }
                S_GDATA32 | S_LDATA32 => {
                    let (Some(_ty), Some(offset), Some(segment), Some(name)) =
                        (r.u32(), r.u32(), r.u16(), r.cstr())
                    else {
                        continue;
                    };
                    if let Some(va) = sections.va(segment, offset) {
                        info.data.push(DebugData { va, name: name.to_string() });
                    }
                }
                _ => {}
            }
        }
    } else {
        info.notes.push("the PDB has no symbol record stream".to_string());
    }

    // Procedures with their parameters, module by module.
    let mut procs: Vec<DebugFunction> = Vec::new();
    let mut unread = 0usize;
    let mut r = Reader::new(modules);
    while r.pos + 64 <= modules.len() {
        let start = r.pos;
        let mut m = Reader::at(modules, start + 4 + 28 + 2);
        let (Some(stream), Some(sym_bytes)) = (m.u16(), m.u32()) else { break };
        r.pos = start + 64;
        // Module name and object file name, then padding to 4 bytes.
        if r.cstr().is_none() || r.cstr().is_none() {
            break;
        }
        r.pos = r.pos.next_multiple_of(4);
        if stream == u16::MAX {
            continue;
        }
        let Some(symbols) = msf.stream(usize::from(stream)) else {
            unread += 1;
            continue;
        };
        let Some(body) = symbols.get(4..(sym_bytes as usize).min(symbols.len())) else { continue };
        read_module(body, &sections, &types, ipi.as_ref(), &mut procs, &mut info.data);
    }
    if unread > 0 {
        info.notes.push(format!("{unread} module symbol streams could not be read"));
    }
    // A procedure's details go to the public symbol at its address (whose name is the
    // decorated one, when the language decorates); procedures without one are added.
    info.finish();
    procs.sort_by_key(|f| f.va);
    procs.dedup_by_key(|f| f.va);
    for p in procs {
        match info.functions.binary_search_by_key(&p.va, |f| f.va) {
            Ok(i) => {
                let f = &mut info.functions[i];
                f.params = p.params;
                f.ret = p.ret;
                f.variadic = p.variadic;
            }
            Err(i) => info.functions.insert(i, p),
        }
    }
    Ok((identity, info))
}

/// The procedures (with parameters) and file-level data of one module's symbols.
fn read_module(
    body: &[u8],
    sections: &Sections,
    types: &TypeNames<'_>,
    ipi: Option<&Types>,
    procs: &mut Vec<DebugFunction>,
    data: &mut Vec<DebugData>,
) {
    // Nesting inside the current procedure: 1 = the procedure's own scope.
    let mut depth = 0u32;
    let mut current: Option<DebugFunction> = None;
    let mut locals: Vec<DebugParam> = Vec::new();
    for (kind, record) in records(body) {
        let mut r = Reader::new(record);
        match kind {
            S_GPROC32 | S_LPROC32 | S_GPROC32_ID | S_LPROC32_ID => {
                if depth == 0 {
                    let fields = (|| {
                        r.skip(24)?;
                        let ty = r.u32()?;
                        let offset = r.u32()?;
                        let segment = r.u16()?;
                        r.u8()?;
                        let name = r.cstr()?;
                        Some((ty, offset, segment, name))
                    })();
                    if let Some((ty, offset, segment, name)) = fields
                        && let Some(va) = sections.va(segment, offset)
                    {
                        let ty = if matches!(kind, S_GPROC32_ID | S_LPROC32_ID) {
                            function_type(ipi, ty)
                        } else {
                            Some(ty)
                        };
                        let (ret, params, variadic) = match ty.and_then(|t| types.procedure(t)) {
                            Some((ret, params, variadic)) => (ret, Some(params), variadic),
                            None => (String::new(), None, false),
                        };
                        current = Some(DebugFunction { va, name: name.to_string(), params, ret, variadic });
                        locals.clear();
                    }
                }
                depth += 1;
            }
            S_BLOCK32 | S_THUNK32 | S_SEPCODE | S_INLINESITE | S_INLINESITE2 => depth += 1,
            S_END | S_PROC_ID_END | S_INLINESITE_END => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(mut f) = current.take()
                {
                    merge_parameters(&mut f, &locals);
                    procs.push(f);
                }
            }
            S_LOCAL if depth == 1 && current.is_some() => {
                let (Some(ty), Some(flags), Some(name)) = (r.u32(), r.u16(), r.cstr()) else { continue };
                if flags & LOCAL_PARAM != 0 {
                    let mut text = String::new();
                    let class = types.name(ty, &mut text, 0);
                    locals.push(DebugParam { name: name.to_string(), ty: text, class });
                }
            }
            S_GDATA32 | S_LDATA32 if depth == 0 => {
                let (Some(_ty), Some(offset), Some(segment), Some(name)) =
                    (r.u32(), r.u32(), r.u16(), r.cstr())
                else {
                    continue;
                };
                if let Some(va) = sections.va(segment, offset) {
                    data.push(DebugData { va, name: name.to_string() });
                }
            }
            _ => {}
        }
    }
}

/// The type of an `LF_FUNC_ID` / `LF_MFUNC_ID` item.
fn function_type(ipi: Option<&Types>, item: u32) -> Option<u32> {
    let (kind, data) = ipi?.get(item)?;
    if !matches!(kind, LF_FUNC_ID | LF_MFUNC_ID) {
        return None;
    }
    let mut r = Reader::new(data);
    r.skip(4)?;
    r.u32()
}

/// Parameter names from the `S_LOCAL` records: given to the procedure type's parameters when
/// the counts agree (`this` added first for a member function); the list itself when the type is
/// unknown.
fn merge_parameters(f: &mut DebugFunction, locals: &[DebugParam]) {
    // A member function's type lists its parameters without `this`, which its locals have
    // first.
    if let (Some(params), Some(this)) = (&mut f.params, locals.first())
        && locals.len() == params.len() + 1
        && this.name == "this"
    {
        params.insert(0, this.clone());
    }
    match &mut f.params {
        Some(params) if params.len() == locals.len() => {
            for (p, l) in params.iter_mut().zip(locals) {
                p.name.clone_from(&l.name);
            }
        }
        Some(_) => {}
        None if !locals.is_empty() => f.params = Some(locals.to_vec()),
        None => {}
    }
}

/// One module (object file) of a PDB's DBI stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PdbModule {
    /// The module name: the object's path, or `Import:KERNEL32.dll`, `* Linker *`.
    pub name: String,
    /// The object file name: the library the object came from (`…\libcmt.lib`), or the object
    /// path again for an object linked directly.
    pub object: String,
    /// The compiler back end that made it (`S_COMPILE3`: major, minor, build, qfe), when the
    /// module's symbols say.
    pub compiler: Option<[u16; 4]>,
}

/// Which module every byte of code came from: what tells a program's own functions from the
/// libraries linked into it.
#[derive(Clone, Debug, Default)]
pub struct PdbModules {
    /// The DBI stream's age (the linker writes the CodeView record's age there; tools that
    /// rewrite a PDB raise only the information stream's).
    pub dbi_age: u32,
    pub modules: Vec<PdbModule>,
    /// Code section contributions: (address, size, module index), sorted by address.
    pub code: Vec<(u64, u32, u32)>,
}

impl PdbModules {
    /// The module whose code contribution holds `va`.
    pub fn module_at(&self, va: u64) -> Option<&PdbModule> {
        let i = self.code.partition_point(|c| c.0 <= va).checked_sub(1)?;
        let (start, size, module) = self.code[i];
        (va - start < u64::from(size)).then(|| self.modules.get(module as usize)).flatten()
    }
}

const S_COMPILE3: u16 = 0x113c;
/// Section contribution flag: the contribution is code.
const SCN_CNT_CODE: u32 = 0x20;

/// Reads the module list, the compiler of each module and the code section contributions of a
/// PDB (`image_base` and `section_rvas` as for [`read`]).
pub fn modules(data: &[u8], image_base: u64, section_rvas: &[u64]) -> Result<PdbModules, PdbError> {
    let msf = Msf::open(data)?;
    let dbi = msf.stream(3).ok_or(PdbError::Malformed("no DBI stream"))?;
    let bad = PdbError::Malformed("DBI header");
    let mut r = Reader::new(&dbi);
    r.skip(8).ok_or(bad.clone())?;
    let dbi_age = r.u32().ok_or(bad.clone())?;
    r.skip(12).ok_or(bad.clone())?;
    let module_info = r.u32().ok_or(bad.clone())? as usize;
    let contrib_size = r.u32().ok_or(bad.clone())? as usize;
    // Section map, source info, type server map, MFC index, optional debug header, EC.
    let mut sizes = [0usize; 6];
    for size in &mut sizes {
        *size = r.u32().ok_or(bad.clone())? as usize;
    }
    let [section_map, sources, type_servers, _mfc, optional, ec] = sizes;
    // The section headers stream, for addresses (as `read` does).
    let optional_at = [module_info, contrib_size, section_map, sources, type_servers, ec]
        .iter()
        .try_fold(64usize, |at, &n| at.checked_add(n))
        .ok_or(PdbError::Malformed("DBI substream sizes"))?;
    let optional_header = dbi.get(optional_at..optional_at.saturating_add(optional)).unwrap_or(&[]);
    let headers = optional_header
        .get(10..12)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .filter(|&s| s != u16::MAX)
        .and_then(|s| msf.stream(usize::from(s)));
    let rvas: Vec<u64> = match headers {
        Some(headers) => headers
            .as_chunks::<40>()
            .0
            .iter()
            .map(|h| u64::from(u32::from_le_bytes([h[12], h[13], h[14], h[15]])))
            .collect(),
        None => section_rvas.to_vec(),
    };
    let sections = Sections { rvas, image_base };
    let info = dbi.get(64..64usize.saturating_add(module_info)).ok_or(PdbError::Malformed("module info"))?;
    let mut out = PdbModules { dbi_age, ..PdbModules::default() };
    let mut r = Reader::new(info);
    while r.pos + 64 <= info.len() {
        let start = r.pos;
        let mut m = Reader::at(info, start + 34);
        let (Some(stream), Some(sym_bytes)) = (m.u16(), m.u32()) else { break };
        r.pos = start + 64;
        let (Some(name), Some(object)) = (r.cstr(), r.cstr()) else { break };
        r.pos = r.pos.next_multiple_of(4);
        let compiler = (stream != u16::MAX)
            .then(|| msf.stream(usize::from(stream)))
            .flatten()
            .and_then(|s| compiler_of(s.get(4..(sym_bytes as usize).min(s.len()))?));
        out.modules.push(PdbModule { name: name.to_string(), object: object.to_string(), compiler });
    }
    let contrib_at = 64usize.saturating_add(module_info);
    let contrib = dbi.get(contrib_at..contrib_at.saturating_add(contrib_size)).unwrap_or(&[]);
    let mut r = Reader::new(contrib);
    // Version 2 entries carry the COFF section index after the 28 bytes of version 1.
    let stride = match r.u32() {
        Some(0xf131_51e4) => 32,
        Some(_) => 28,
        None => 28,
    };
    while let Some(entry) = r.bytes(stride) {
        let mut e = Reader::new(entry);
        let (Some(section), Some(_), Some(offset), Some(size), Some(flags), Some(module)) =
            (e.u16(), e.u16(), e.u32(), e.u32(), e.u32(), e.u16())
        else {
            break;
        };
        if flags & SCN_CNT_CODE == 0 || size == 0 || usize::from(module) >= out.modules.len() {
            continue;
        }
        if let Some(va) = sections.va(section, offset) {
            out.code.push((va, size, u32::from(module)));
        }
    }
    out.code.sort_unstable();
    Ok(out)
}

/// The back end version of a module's first `S_COMPILE3` record.
fn compiler_of(symbols: &[u8]) -> Option<[u16; 4]> {
    let (_, body) = records(symbols).find(|&(kind, _)| kind == S_COMPILE3)?;
    let mut r = Reader::at(body, 14);
    Some([r.u16()?, r.u16()?, r.u16()?, r.u16()?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_a_pdb() {
        assert_eq!(identity(b"MZ\x90\x00").err(), Some(PdbError::NotPdb));
        assert_eq!(read(b"", 0, &[]).err(), Some(PdbError::NotPdb));
        let mut fake = MAGIC.to_vec();
        fake.extend_from_slice(&[0xff; 24]);
        assert!(matches!(identity(&fake), Err(PdbError::Malformed(_))));
    }

    #[test]
    fn simple_types() {
        let names = TypeNames { tpi: None };
        let mut out = String::new();
        assert_eq!(names.name(0x0074, &mut out, 0), ParamClass::Int);
        assert_eq!(out, "int");
        out.clear();
        assert_eq!(names.name(0x0670, &mut out, 0), ParamClass::Int);
        assert_eq!(out, "char*");
        out.clear();
        assert_eq!(names.name(0x0041, &mut out, 0), ParamClass::Float);
        assert_eq!(out, "double");
        out.clear();
        names.name(0x1234, &mut out, 0);
        assert_eq!(out, "?");
    }
}
