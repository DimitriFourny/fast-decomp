//! DWARF in an ELF image, through the `gimli` crate: subprogram names by entry address (the
//! linkage name when there is one), their parameters (names, type names, `...`), and the names
//! of variables at a fixed address (globals and statics outside functions).
//!
//! Read: `.debug_info`, `.debug_abbrev`, `.debug_str`, `.debug_line_str`,
//! `.debug_str_offsets`, `.debug_addr`, `.debug_ranges`, `.debug_rnglists` (found through the
//! section headers, which `fd-image` does not keep for sections that are not loaded). Not
//! read: line tables, locations other than a plain address, type units (`.debug_types`),
//! split DWARF (`.dwo`), compressed sections (a note says so), references to other units.

use gimli::{AttributeValue, DebuggingInformationEntry, EndianSlice, LittleEndian, Unit, UnitOffset};

use crate::debug::{DebugData, DebugFunction, DebugInfo, DebugParam, DebugSource, ParamClass};

type R<'a> = EndianSlice<'a, LittleEndian>;

/// The sections of an ELF64 little-endian file: (name, file bytes, flags).
fn sections(file: &[u8]) -> Option<Vec<(&str, &[u8], u64)>> {
    if file.get(..4)? != b"\x7fELF" || *file.get(4)? != 2 || *file.get(5)? != 1 {
        return None;
    }
    let u16_at = |at: usize| file.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |at: usize| file.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u64_at = |at: usize| file.get(at..at + 8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes);
    let shoff = usize::try_from(u64_at(0x28)?).ok()?;
    let entsize = usize::from(u16_at(0x3a)?);
    let count = usize::from(u16_at(0x3c)?);
    let names_index = usize::from(u16_at(0x3e)?);
    if entsize < 64 || count == 0 {
        return None;
    }
    let header = |i: usize| -> Option<(u32, u32, u64, &[u8])> {
        let at = shoff.checked_add(i.checked_mul(entsize)?)?;
        let name = u32_at(at)?;
        let kind = u32_at(at + 4)?;
        let flags = u64_at(at + 8)?;
        let offset = usize::try_from(u64_at(at + 24)?).ok()?;
        let size = usize::try_from(u64_at(at + 32)?).ok()?;
        // SHT_NOBITS has no bytes in the file.
        let bytes = if kind == 8 { &[][..] } else { file.get(offset..offset.checked_add(size)?)? };
        Some((name, kind, flags, bytes))
    };
    let (_, _, _, names) = header(names_index)?;
    let mut out = Vec::new();
    for i in 0..count {
        let Some((name, _, flags, bytes)) = header(i) else { continue };
        let Some(rest) = names.get(name as usize..) else { continue };
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        if let Ok(name) = std::str::from_utf8(&rest[..end]) {
            out.push((name, bytes, flags));
        }
    }
    Some(out)
}

/// `SHF_COMPRESSED`.
const SHF_COMPRESSED: u64 = 0x800;

/// The file ranges of the `.debug_*` sections (for tests that mutate them).
#[doc(hidden)]
pub fn debug_section_ranges(file: &[u8]) -> Vec<std::ops::Range<usize>> {
    let base = file.as_ptr() as usize;
    sections(file)
        .unwrap_or_default()
        .iter()
        .filter(|(name, bytes, _)| name.starts_with(".debug_") && !bytes.is_empty())
        .map(|(_, bytes, _)| {
            let start = bytes.as_ptr() as usize - base;
            start..start + bytes.len()
        })
        .collect()
}

/// Whether the ELF file has a `.debug_info` section.
pub fn has_dwarf(file: &[u8]) -> bool {
    sections(file)
        .is_some_and(|s| s.iter().any(|(name, bytes, _)| *name == ".debug_info" && !bytes.is_empty()))
}

/// Reads the names of the DWARF in an ELF file; `Err` with the reason when there is none to
/// read.
pub fn read(file: &[u8]) -> Result<DebugInfo, String> {
    let sections = sections(file).ok_or("not an ELF64 little-endian file with section headers")?;
    let mut info = DebugInfo::new(DebugSource::Dwarf);
    let compressed: Vec<&str> = sections
        .iter()
        .filter(|(n, _, f)| n.starts_with(".debug_") && f & SHF_COMPRESSED != 0)
        .map(|s| s.0)
        .collect();
    if !compressed.is_empty() {
        return Err(format!("compressed DWARF sections are not read ({})", compressed.join(", ")));
    }
    let find = |name: &str| sections.iter().find(|(n, _, _)| *n == name).map_or(&[][..], |s| s.1);
    if find(".debug_info").is_empty() {
        return Err("no .debug_info section".to_string());
    }
    let dwarf = gimli::Dwarf::load(|id| -> Result<R<'_>, gimli::Error> {
        Ok(EndianSlice::new(find(id.name()), LittleEndian))
    })
    .map_err(|e| format!("DWARF: {e}"))?;
    let mut units = dwarf.units();
    let mut failures = 0usize;
    loop {
        let header = match units.next() {
            Ok(Some(header)) => header,
            Ok(None) => break,
            Err(e) => {
                info.notes.push(format!("DWARF unit headers: {e} (the units after it are not read)"));
                break;
            }
        };
        let unit = match dwarf.unit(header) {
            Ok(unit) => unit,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        if read_unit(&dwarf, &unit, &mut info).is_err() {
            failures += 1;
        }
    }
    if failures > 0 {
        info.notes.push(format!("{failures} DWARF units could not be read to their end"));
    }
    info.finish();
    Ok(info)
}

/// What encloses the entry being read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Subprogram,
    Other,
}

fn read_unit<'a>(dwarf: &gimli::Dwarf<R<'a>>, unit: &Unit<R<'a>>, info: &mut DebugInfo) -> gimli::Result<()> {
    let mut entries = unit.entries();
    let mut scopes: Vec<(isize, Scope)> = Vec::new();
    // The function whose parameters are read: its depth and index in `info.functions`.
    let mut current: Option<(isize, usize)> = None;
    while let Some(entry) = entries.next_dfs()? {
        let depth = entry.depth();
        while scopes.last().is_some_and(|&(d, _)| d >= depth) {
            scopes.pop();
        }
        if current.is_some_and(|(d, _)| d >= depth) {
            current = None;
        }
        let in_function = scopes.iter().any(|&(_, s)| s == Scope::Subprogram);
        match entry.tag() {
            gimli::DW_TAG_subprogram => {
                if !in_function
                    && let Some(va) = entry_address(dwarf, unit, entry)?
                    && let Some(name) = name_of(dwarf, unit, entry, 0)
                {
                    info.functions.push(DebugFunction {
                        va,
                        name,
                        params: Some(Vec::new()),
                        ret: type_text(dwarf, unit, entry).0,
                        variadic: false,
                    });
                    current = Some((depth, info.functions.len() - 1));
                }
                scopes.push((depth, Scope::Subprogram));
            }
            gimli::DW_TAG_formal_parameter => {
                if let Some((d, index)) = current
                    && depth == d + 1
                {
                    let name = name_of(dwarf, unit, entry, 0).unwrap_or_default();
                    let (ty, class) = type_text(dwarf, unit, entry);
                    if let Some(params) = info.functions.get_mut(index).and_then(|f| f.params.as_mut()) {
                        params.push(DebugParam { name, ty, class });
                    }
                }
            }
            gimli::DW_TAG_unspecified_parameters => {
                if let Some((d, index)) = current
                    && depth == d + 1
                    && let Some(f) = info.functions.get_mut(index)
                {
                    f.variadic = true;
                }
            }
            gimli::DW_TAG_variable => {
                if !in_function
                    && let Some(va) = fixed_address(dwarf, unit, entry)
                    && let Some(name) = name_of(dwarf, unit, entry, 0)
                {
                    info.data.push(DebugData { va, name });
                }
            }
            _ => {
                if entry.has_children() {
                    scopes.push((depth, Scope::Other));
                }
            }
        }
    }
    Ok(())
}

/// The entry address of a subprogram that has code: `DW_AT_low_pc`, else the start of its
/// first range (gcc lists the main part before a `.cold` part); `None` for declarations and
/// abstract instances.
fn entry_address<'a>(
    dwarf: &gimli::Dwarf<R<'a>>,
    unit: &Unit<R<'a>>,
    entry: &DebuggingInformationEntry<R<'a>>,
) -> gimli::Result<Option<u64>> {
    if let Some(value) = entry.attr_value(gimli::DW_AT_low_pc) {
        return dwarf.attr_address(unit, value);
    }
    if entry.attr(gimli::DW_AT_ranges).is_none() {
        return Ok(None);
    }
    let mut ranges = dwarf.die_ranges(unit, entry)?;
    Ok(ranges.next()?.map(|r| r.begin))
}

/// The address of a variable whose location is one `DW_OP_addr` / `DW_OP_addrx`.
fn fixed_address<'a>(
    dwarf: &gimli::Dwarf<R<'a>>,
    unit: &Unit<R<'a>>,
    entry: &DebuggingInformationEntry<R<'a>>,
) -> Option<u64> {
    let AttributeValue::Exprloc(expr) = entry.attr_value(gimli::DW_AT_location)? else { return None };
    let bytes = expr.0.slice();
    match *bytes.first()? {
        // DW_OP_addr <8 bytes>, nothing after it.
        0x03 if bytes.len() == 9 => bytes.get(1..9).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes),
        // DW_OP_addrx <uleb index>.
        0xa1 => {
            let mut index = 0u64;
            for (i, &b) in bytes.iter().skip(1).enumerate() {
                if i >= 9 {
                    return None;
                }
                index |= u64::from(b & 0x7f) << (7 * i);
                if b & 0x80 == 0 {
                    return (i + 2 == bytes.len())
                        .then(|| dwarf.address(unit, gimli::DebugAddrIndex(index as usize)).ok())
                        .flatten();
                }
            }
            None
        }
        _ => None,
    }
}

/// The entry an attribute refers to, inside this unit.
fn referenced<'a>(
    unit: &Unit<R<'a>>,
    entry: &DebuggingInformationEntry<R<'a>>,
    attr: gimli::DwAt,
) -> Option<DebuggingInformationEntry<R<'a>>> {
    match entry.attr_value(attr)? {
        AttributeValue::UnitRef(offset) => unit.entry(offset).ok(),
        _ => None,
    }
}

fn string_attr<'a>(
    dwarf: &gimli::Dwarf<R<'a>>,
    unit: &Unit<R<'a>>,
    entry: &DebuggingInformationEntry<R<'a>>,
    attr: gimli::DwAt,
) -> Option<String> {
    let value = entry.attr_value(attr)?;
    let s = dwarf.attr_string(unit, value).ok()?;
    let s = s.to_string_lossy();
    (!s.is_empty()).then(|| s.into_owned())
}

/// The linkage name, else the name, of an entry or of the declaration or abstract instance it
/// refers to.
fn name_of<'a>(
    dwarf: &gimli::Dwarf<R<'a>>,
    unit: &Unit<R<'a>>,
    entry: &DebuggingInformationEntry<R<'a>>,
    depth: u32,
) -> Option<String> {
    if depth > 4 {
        return None;
    }
    string_attr(dwarf, unit, entry, gimli::DW_AT_linkage_name)
        .or_else(|| string_attr(dwarf, unit, entry, gimli::DW_AT_MIPS_linkage_name))
        .or_else(|| string_attr(dwarf, unit, entry, gimli::DW_AT_name))
        .or_else(|| {
            [gimli::DW_AT_specification, gimli::DW_AT_abstract_origin].into_iter().find_map(|attr| {
                referenced(unit, entry, attr).and_then(|e| name_of(dwarf, unit, &e, depth + 1))
            })
        })
}

/// The C text and class of an entry's `DW_AT_type` (or of the entry it refers to).
fn type_text<'a>(
    dwarf: &gimli::Dwarf<R<'a>>,
    unit: &Unit<R<'a>>,
    entry: &DebuggingInformationEntry<R<'a>>,
) -> (String, ParamClass) {
    let mut out = String::new();
    let offset = match entry.attr_value(gimli::DW_AT_type) {
        Some(AttributeValue::UnitRef(offset)) => Some(offset),
        _ => [gimli::DW_AT_abstract_origin, gimli::DW_AT_specification].into_iter().find_map(|attr| {
            match referenced(unit, entry, attr)?.attr_value(gimli::DW_AT_type)? {
                AttributeValue::UnitRef(offset) => Some(offset),
                _ => None,
            }
        }),
    };
    let class = match offset {
        Some(offset) => type_name(dwarf, unit, offset, &mut out, 0),
        // A subprogram without a type returns nothing.
        None if entry.tag() == gimli::DW_TAG_subprogram => {
            out.push_str("void");
            ParamClass::Other
        }
        None => ParamClass::Other,
    };
    (out, class)
}

fn type_name<'a>(
    dwarf: &gimli::Dwarf<R<'a>>,
    unit: &Unit<R<'a>>,
    offset: UnitOffset,
    out: &mut String,
    depth: u32,
) -> ParamClass {
    if depth > 8 || out.len() > 200 {
        out.push('?');
        return ParamClass::Other;
    }
    let Ok(entry) = unit.entry(offset) else {
        out.push('?');
        return ParamClass::Other;
    };
    let name = string_attr(dwarf, unit, &entry, gimli::DW_AT_name);
    let inner = match entry.attr_value(gimli::DW_AT_type) {
        Some(AttributeValue::UnitRef(o)) => Some(o),
        _ => None,
    };
    let pointee = |out: &mut String| match inner {
        Some(o) => {
            type_name(dwarf, unit, o, out, depth + 1);
        }
        None => out.push_str("void"),
    };
    match entry.tag() {
        gimli::DW_TAG_base_type => {
            out.push_str(name.as_deref().unwrap_or("?"));
            let encoding = entry.attr_value(gimli::DW_AT_encoding);
            let size = entry.attr_value(gimli::DW_AT_byte_size).and_then(|v| v.udata_value()).unwrap_or(0);
            match encoding {
                Some(AttributeValue::Encoding(gimli::DW_ATE_float)) if size <= 8 => ParamClass::Float,
                Some(AttributeValue::Encoding(gimli::DW_ATE_float | gimli::DW_ATE_complex_float)) => {
                    ParamClass::Other
                }
                _ if size <= 8 => ParamClass::Int,
                _ => ParamClass::Other,
            }
        }
        gimli::DW_TAG_pointer_type | gimli::DW_TAG_ptr_to_member_type => {
            pointee(out);
            out.push('*');
            ParamClass::Int
        }
        gimli::DW_TAG_reference_type => {
            pointee(out);
            out.push('&');
            ParamClass::Int
        }
        gimli::DW_TAG_rvalue_reference_type => {
            pointee(out);
            out.push_str("&&");
            ParamClass::Int
        }
        gimli::DW_TAG_const_type
        | gimli::DW_TAG_volatile_type
        | gimli::DW_TAG_restrict_type
        | gimli::DW_TAG_atomic_type => {
            let class = match inner {
                Some(o) => type_name(dwarf, unit, o, out, depth + 1),
                None => {
                    out.push_str("void");
                    ParamClass::Other
                }
            };
            out.push_str(match entry.tag() {
                gimli::DW_TAG_const_type => " const",
                gimli::DW_TAG_volatile_type => " volatile",
                gimli::DW_TAG_restrict_type => " restrict",
                _ => " _Atomic",
            });
            class
        }
        gimli::DW_TAG_typedef => {
            out.push_str(name.as_deref().unwrap_or("?"));
            // The class is the type's.
            match inner {
                Some(o) => type_name(dwarf, unit, o, &mut String::new(), depth + 1),
                None => ParamClass::Other,
            }
        }
        gimli::DW_TAG_structure_type | gimli::DW_TAG_class_type | gimli::DW_TAG_union_type => {
            out.push_str(if entry.tag() == gimli::DW_TAG_union_type { "union " } else { "struct " });
            out.push_str(name.as_deref().unwrap_or("{anonymous}"));
            ParamClass::Other
        }
        gimli::DW_TAG_enumeration_type => {
            out.push_str("enum ");
            out.push_str(name.as_deref().unwrap_or("{anonymous}"));
            ParamClass::Int
        }
        gimli::DW_TAG_array_type => {
            pointee(out);
            out.push_str("[]");
            ParamClass::Other
        }
        gimli::DW_TAG_subroutine_type => {
            out.push_str("fn");
            ParamClass::Other
        }
        gimli::DW_TAG_unspecified_type => {
            out.push_str(name.as_deref().unwrap_or("?"));
            ParamClass::Int
        }
        _ => {
            out.push('?');
            ParamClass::Other
        }
    }
}
