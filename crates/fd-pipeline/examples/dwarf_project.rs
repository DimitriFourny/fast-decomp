//! Test support (`docs/reference/PROJECT.md`, "Measured"): a project made from the DWARF of a `-g` build,
//! to apply to the stripped copy of the same build and measure what a project does at scale.
//!
//! ```sh
//! gcc -O2 -g -o prog-g ... && strip -o prog prog-g
//! fast-decomp project init prog
//! cargo run --release -p fd-pipeline --example dwarf_project -- prog-g prog.fdproj
//! ```
//!
//! Writes `types.h` (every structure, union, enum and typedef the debug information describes,
//! each member at its `@ offset`, each structure `@size`d; bit-fields left out) and
//! `annotations.jsonl` (a `func` record per function with code: its symbol's name, and its
//! prototype unless the symbol is a compiler clone (`.isra`, `.constprop`, `.part`), whose
//! parameters are not the source's; a `global` record per variable at a fixed address). Names
//! come from the symbol table, as they would in the unstripped binary.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use gimli::{AttributeValue, EndianSlice, LittleEndian, UnitOffset};

type R<'a> = EndianSlice<'a, LittleEndian>;
type Entry<'a> = gimli::DebuggingInformationEntry<R<'a>>;

/// The names `fd-project` knows without a declaration (a typedef of one is not written).
const BUILTINS: &[&str] = &[
    "int8_t",
    "int16_t",
    "int32_t",
    "int64_t",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "size_t",
    "ssize_t",
    "ptrdiff_t",
    "intptr_t",
    "uintptr_t",
    "wchar_t",
    "char16_t",
    "char32_t",
    "bool",
    "BYTE",
    "WORD",
    "DWORD",
    "QWORD",
    "INT",
    "UINT",
    "LONG",
    "ULONG",
    "BOOL",
    "BOOLEAN",
    "SIZE_T",
    "WCHAR",
    "int128_t",
    "uint128_t",
];

#[derive(Default)]
struct Out {
    /// Tag → definition.
    records: BTreeMap<String, String>,
    /// Enum tag → definition.
    enums: BTreeMap<String, String>,
    /// Typedefs in the order they must be declared.
    typedefs: Vec<String>,
    typedef_names: HashSet<String>,
    /// Global offset of a type entry → the tag it was given.
    tags: HashMap<usize, String>,
    /// Tags in use (definitions written or being written).
    taken: HashSet<String>,
    enumerators: HashSet<String>,
    /// Structures named but not yet defined (of the current unit).
    pending: Vec<UnitOffset>,
    funcs: BTreeMap<u64, (String, Option<String>)>,
    globals: BTreeMap<u64, (String, String)>,
    skipped_types: u32,
}

struct UnitCx<'a, 'd> {
    dwarf: &'d gimli::Dwarf<R<'a>>,
    unit: &'d gimli::Unit<R<'a>>,
}

impl<'a> UnitCx<'a, '_> {
    fn name(&self, e: &Entry<'a>) -> Option<String> {
        let mut at = e.attr_value(gimli::DW_AT_name);
        if at.is_none() {
            for origin in [gimli::DW_AT_abstract_origin, gimli::DW_AT_specification] {
                if let Some(AttributeValue::UnitRef(o)) = e.attr_value(origin)
                    && let Ok(oe) = self.unit.entry(o)
                {
                    return self.name(&oe);
                }
            }
        }
        at.take()
            .and_then(|v| self.dwarf.attr_string(self.unit, v).ok())
            .map(|s| s.to_string_lossy().into_owned())
    }

    fn type_of(&self, e: &Entry<'a>) -> Option<UnitOffset> {
        match e.attr_value(gimli::DW_AT_type) {
            Some(AttributeValue::UnitRef(r)) => Some(r),
            _ => {
                for origin in [gimli::DW_AT_abstract_origin, gimli::DW_AT_specification] {
                    if let Some(AttributeValue::UnitRef(o)) = e.attr_value(origin)
                        && let Ok(oe) = self.unit.entry(o)
                    {
                        return self.type_of(&oe);
                    }
                }
                None
            }
        }
    }

    fn global(&self, off: UnitOffset) -> usize {
        off.to_debug_info_offset(&self.unit.header).map_or(off.0, |o| o.0)
    }

    fn udata(e: &Entry<'a>, at: gimli::DwAt) -> Option<u64> {
        match e.attr_value(at) {
            Some(AttributeValue::Udata(v)) => Some(v),
            Some(AttributeValue::Data1(v)) => Some(u64::from(v)),
            Some(AttributeValue::Data2(v)) => Some(u64::from(v)),
            Some(AttributeValue::Data4(v)) => Some(u64::from(v)),
            Some(AttributeValue::Data8(v)) => Some(v),
            Some(AttributeValue::Sdata(v)) => u64::try_from(v).ok(),
            _ => None,
        }
    }

    fn children(&self, off: UnitOffset) -> Vec<UnitOffset> {
        let mut out = Vec::new();
        let Ok(mut tree) = self.unit.entries_tree(Some(off)) else { return out };
        let Ok(root) = tree.root() else { return out };
        let mut children = root.children();
        while let Ok(Some(child)) = children.next() {
            out.push(child.entry().offset());
        }
        out
    }

    /// `ty` declaring `inner` in C (`char *name`, `int (*cb)(int)`); `None` for what the
    /// dialect cannot say.
    fn decl(&self, out: &mut Out, ty: Option<UnitOffset>, inner: &str, depth: u32) -> Option<String> {
        let join = |base: &str, inner: &str| {
            if inner.is_empty() {
                base.to_string()
            } else if inner.starts_with('[') {
                format!("{base}{inner}")
            } else {
                format!("{base} {inner}")
            }
        };
        if depth > 40 {
            return None;
        }
        let Some(off) = ty else { return Some(join("void", inner)) };
        let e = self.unit.entry(off).ok()?;
        match e.tag() {
            gimli::DW_TAG_base_type => {
                let name = self.name(&e)?;
                let c = match name.as_str() {
                    "long int" => "long",
                    "long unsigned int" => "unsigned long",
                    "short int" => "short",
                    "short unsigned int" => "unsigned short",
                    "long long int" => "long long",
                    "long long unsigned int" => "unsigned long long",
                    "_Bool" => "bool",
                    "__int128 unsigned" => "unsigned __int128",
                    "char" | "signed char" | "unsigned char" | "int" | "unsigned int" | "float"
                    | "double" | "long double" | "__int128" | "bool" | "wchar_t" | "char16_t"
                    | "char32_t" => name.as_str(),
                    _ => return None,
                };
                Some(join(c, inner))
            }
            gimli::DW_TAG_pointer_type
            | gimli::DW_TAG_reference_type
            | gimli::DW_TAG_rvalue_reference_type => {
                let target = self.type_of(&e);
                let wrapped = match target.and_then(|t| self.unit.entry(t).ok()).map(|t| t.tag()) {
                    Some(gimli::DW_TAG_array_type | gimli::DW_TAG_subroutine_type) => format!("(*{inner})"),
                    _ => format!("*{inner}"),
                };
                self.decl(out, target, &wrapped, depth + 1)
            }
            gimli::DW_TAG_const_type => {
                let inner_decl = self.decl(out, self.type_of(&e), inner, depth + 1)?;
                Some(if inner_decl.starts_with("const ") {
                    inner_decl
                } else {
                    format!("const {inner_decl}")
                })
            }
            gimli::DW_TAG_volatile_type | gimli::DW_TAG_restrict_type | gimli::DW_TAG_atomic_type => {
                self.decl(out, self.type_of(&e), inner, depth + 1)
            }
            gimli::DW_TAG_typedef => {
                let name = self.name(&e)?;
                if !BUILTINS.contains(&name.as_str()) && !out.typedef_names.contains(&name) {
                    out.typedef_names.insert(name.clone());
                    let target = self.type_of(&e);
                    // A typedef of an anonymous record names it.
                    if let Some(t) = target
                        && let Ok(te) = self.unit.entry(t)
                        && matches!(
                            te.tag(),
                            gimli::DW_TAG_structure_type
                                | gimli::DW_TAG_union_type
                                | gimli::DW_TAG_enumeration_type
                        )
                        && self.name(&te).is_none()
                    {
                        out.tags.entry(self.global(t)).or_insert_with(|| name.clone());
                    }
                    match self.decl(out, target, &name, depth + 1) {
                        Some(text) => out.typedefs.push(format!("typedef {text};")),
                        None => {
                            out.typedef_names.remove(&name);
                            out.skipped_types += 1;
                            return None;
                        }
                    }
                }
                Some(join(&name, inner))
            }
            gimli::DW_TAG_structure_type | gimli::DW_TAG_union_type | gimli::DW_TAG_class_type => {
                // The tag now, the definition later (`define_pending`): a typedef or member
                // that names a structure needs no definition before it.
                let tag = self.tag_of(out, off, &e)?;
                let kind = if e.tag() == gimli::DW_TAG_union_type { "union" } else { "struct" };
                Some(join(&format!("{kind} {tag}"), inner))
            }
            gimli::DW_TAG_enumeration_type => {
                let tag = self.enumeration(out, off, &e)?;
                Some(join(&format!("enum {tag}"), inner))
            }
            gimli::DW_TAG_array_type => {
                let mut dims = String::new();
                for c in self.children(off) {
                    let Ok(sub) = self.unit.entry(c) else { continue };
                    if sub.tag() != gimli::DW_TAG_subrange_type {
                        continue;
                    }
                    match (Self::udata(&sub, gimli::DW_AT_count), Self::udata(&sub, gimli::DW_AT_upper_bound))
                    {
                        (Some(n), _) => {
                            let _ = write!(dims, "[{n}]");
                        }
                        (None, Some(u)) => {
                            let _ = write!(dims, "[{}]", u + 1);
                        }
                        _ => dims.push_str("[]"),
                    }
                }
                if dims.is_empty() {
                    dims.push_str("[]");
                }
                self.decl(out, self.type_of(&e), &format!("{inner}{dims}"), depth + 1)
            }
            gimli::DW_TAG_subroutine_type => {
                let mut params = Vec::new();
                for c in self.children(off) {
                    let Ok(p) = self.unit.entry(c) else { continue };
                    match p.tag() {
                        gimli::DW_TAG_formal_parameter => {
                            params.push(self.decl(out, self.type_of(&p), "", depth + 1)?)
                        }
                        gimli::DW_TAG_unspecified_parameters => params.push("...".to_string()),
                        _ => {}
                    }
                }
                if params.is_empty() {
                    params.push("void".to_string());
                }
                self.decl(out, self.type_of(&e), &format!("{inner}({})", params.join(", ")), depth + 1)
            }
            gimli::DW_TAG_unspecified_type => Some(join("void", inner)),
            _ => None,
        }
    }

    fn fresh_tag(out: &mut Out, base: &str) -> String {
        let mut tag = base.to_string();
        let mut k = 2;
        while out.taken.contains(&tag) || out.tags.values().any(|t| *t == tag) {
            tag = format!("{base}_{k}");
            k += 1;
        }
        tag
    }

    /// The tag of a structure or union, its definition queued (written once).
    fn tag_of(&self, out: &mut Out, off: UnitOffset, e: &Entry<'a>) -> Option<String> {
        let key = self.global(off);
        if let Some(tag) = out.tags.get(&key) {
            if !out.records.contains_key(tag) && !out.pending.contains(&off) {
                out.pending.push(off);
            }
            return Some(tag.clone());
        }
        let declaration = matches!(e.attr_value(gimli::DW_AT_declaration), Some(AttributeValue::Flag(true)));
        let tag = match self.name(e) {
            Some(n) => n,
            None => Self::fresh_tag(out, &format!("anon_{key:x}")),
        };
        out.tags.insert(key, tag.clone());
        if !declaration && !out.records.contains_key(&tag) {
            out.pending.push(off);
        }
        Some(tag)
    }

    /// Writes the definitions queued by `tag_of`.
    fn define_pending(&self, out: &mut Out) {
        while let Some(off) = out.pending.pop() {
            if let Ok(e) = self.unit.entry(off) {
                self.record(out, off, &e, 0);
            }
        }
    }

    /// The definition of a structure or union, written once per tag.
    fn record(&self, out: &mut Out, off: UnitOffset, e: &Entry<'a>, depth: u32) -> Option<String> {
        let key = self.global(off);
        let declaration = matches!(e.attr_value(gimli::DW_AT_declaration), Some(AttributeValue::Flag(true)));
        let tag = out.tags.get(&key).cloned().or_else(|| self.name(e))?;
        // The same tag in another unit, or only declared here: the first definition stands.
        if declaration || out.records.contains_key(&tag) || !out.taken.insert(tag.clone()) {
            return Some(tag);
        }
        out.tags.insert(key, tag.clone());
        let kind = if e.tag() == gimli::DW_TAG_union_type { "union" } else { "struct" };
        let size = Self::udata(e, gimli::DW_AT_byte_size);
        let mut text = format!("{kind} {tag}");
        if let (Some(size), "struct") = (size, kind) {
            let _ = write!(text, " @size({size:#x})");
        }
        text.push_str(" {\n");
        text.push_str(&self.body(out, off, kind, depth, 1));
        text.push_str("};");
        out.records.insert(tag.clone(), text);
        Some(tag)
    }

    /// The members of a structure or union, one per line at `level`; an unnamed member of an
    /// anonymous structure or union inline (`union { ... } @ 0x20;`).
    fn body(&self, out: &mut Out, off: UnitOffset, kind: &str, depth: u32, level: usize) -> String {
        let pad = "    ".repeat(level);
        let mut text = String::new();
        if depth > 32 {
            return text;
        }
        for c in self.children(off) {
            let Ok(m) = self.unit.entry(c) else { continue };
            if m.tag() != gimli::DW_TAG_member || m.attr_value(gimli::DW_AT_bit_size).is_some() {
                continue;
            }
            if m.attr_value(gimli::DW_AT_data_bit_offset).is_some() {
                continue;
            }
            let offset = Self::udata(&m, gimli::DW_AT_data_member_location).unwrap_or(0);
            let member = self.name(&m).unwrap_or_default();
            let at = if kind == "union" && offset == 0 { String::new() } else { format!(" @ {offset:#x}") };
            // An unnamed member of an anonymous structure or union: its members are the
            // enclosing record's.
            if member.is_empty()
                && let Some(t) = self.type_of(&m)
                && let Ok(te) = self.unit.entry(t)
                && matches!(te.tag(), gimli::DW_TAG_structure_type | gimli::DW_TAG_union_type)
                && self.name(&te).is_none()
            {
                let inner = if te.tag() == gimli::DW_TAG_union_type { "union" } else { "struct" };
                let _ = writeln!(text, "{pad}{inner} {{");
                text.push_str(&self.body(out, t, inner, depth + 1, level + 1));
                let _ = writeln!(text, "{pad}}}{at};");
                continue;
            }
            let Some(d) = self.decl(out, self.type_of(&m), &member, depth + 1) else {
                out.skipped_types += 1;
                continue;
            };
            let _ = writeln!(text, "{pad}{d}{at};");
        }
        text
    }

    fn enumeration(&self, out: &mut Out, off: UnitOffset, e: &Entry<'a>) -> Option<String> {
        let key = self.global(off);
        if let Some(tag) = out.tags.get(&key).cloned()
            && out.enums.contains_key(&tag)
        {
            return Some(tag);
        }
        let tag = match (self.name(e), out.tags.get(&key).cloned()) {
            (_, Some(t)) => t,
            (Some(n), None) => n,
            (None, None) => Self::fresh_tag(out, &format!("anon_enum_{key:x}")),
        };
        out.tags.insert(key, tag.clone());
        if out.enums.contains_key(&tag) {
            return Some(tag);
        }
        let mut text = format!("enum {tag} {{");
        for c in self.children(off) {
            let Ok(v) = self.unit.entry(c) else { continue };
            if v.tag() != gimli::DW_TAG_enumerator {
                continue;
            }
            let Some(name) = self.name(&v) else { continue };
            if !out.enumerators.insert(name.clone()) {
                continue;
            }
            let value = match v.attr_value(gimli::DW_AT_const_value) {
                Some(AttributeValue::Sdata(s)) => s as i128,
                Some(AttributeValue::Udata(u)) => u as i128,
                Some(AttributeValue::Data1(u)) => i128::from(u),
                Some(AttributeValue::Data2(u)) => i128::from(u),
                Some(AttributeValue::Data4(u)) => i128::from(u),
                Some(AttributeValue::Data8(u)) => i128::from(u),
                _ => continue,
            };
            let _ = write!(text, " {name} = {value},");
        }
        text.push_str(" };");
        out.enums.insert(tag.clone(), text);
        Some(tag)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [truth, dir] = args.as_slice() else {
        eprintln!("usage: dwarf_project TRUTH_ELF PROJECT_DIR");
        std::process::exit(2);
    };
    let file = std::fs::read(truth).expect("read the -g build");
    let image = fd_pipeline::Image::open(truth).expect("an ELF image");
    // Function symbols by address (the names the unstripped binary has).
    let mut symbols: BTreeMap<u64, String> = BTreeMap::new();
    for s in image.symbols() {
        if s.kind == fd_pipeline::SymbolKind::Function && !s.name.is_empty() {
            symbols.entry(s.va).or_insert_with(|| s.name.to_string());
        }
    }
    let sections = elf_sections(&file);
    let find = |name: &str| sections.iter().find(|(n, _)| n == name).map_or(&[][..], |s| s.1);
    let dwarf = gimli::Dwarf::load(|id| -> Result<_, gimli::Error> {
        Ok(EndianSlice::new(find(id.name()), LittleEndian))
    })
    .expect("DWARF");
    let mut out = Out::default();
    let mut units = dwarf.units();
    let mut skipped_sigs = 0u32;
    while let Ok(Some(header)) = units.next() {
        let Ok(unit) = dwarf.unit(header) else { continue };
        let cx = UnitCx { dwarf: &dwarf, unit: &unit };
        let mut entries = unit.entries();
        while let Ok(Some(e)) = entries.next_dfs() {
            match e.tag() {
                gimli::DW_TAG_subprogram => {
                    let Some(AttributeValue::Addr(low)) = e.attr_value(gimli::DW_AT_low_pc) else { continue };
                    let Some(symbol) = symbols.get(&low).cloned() else { continue };
                    let name = cx.name(e).unwrap_or_else(|| symbol.clone());
                    let clone = symbol.contains('.') || symbol != name;
                    // A clone's symbol (`foo.isra.0`) as an identifier, as the unstripped build
                    // spells it.
                    let symbol = symbol.replace('.', "_");
                    let mut params = Vec::new();
                    let mut ok = !clone;
                    if ok {
                        for c in cx.children(e.offset()) {
                            let Ok(p) = unit.entry(c) else { continue };
                            match p.tag() {
                                gimli::DW_TAG_formal_parameter => {
                                    let pname = cx.name(&p).unwrap_or_default();
                                    match cx.decl(&mut out, cx.type_of(&p), &pname, 0) {
                                        Some(d) => params.push(d),
                                        None => ok = false,
                                    }
                                }
                                gimli::DW_TAG_unspecified_parameters => params.push("...".to_string()),
                                _ => {}
                            }
                        }
                    }
                    let sig = if ok {
                        if params.is_empty() {
                            params.push("void".to_string());
                        }
                        cx.decl(&mut out, cx.type_of(e), &format!("{name}({})", params.join(", ")), 0)
                    } else {
                        None
                    };
                    if sig.is_none() {
                        skipped_sigs += 1;
                    }
                    out.funcs.entry(low).or_insert((symbol, sig));
                }
                gimli::DW_TAG_variable if e.depth() == 1 => {
                    let Some(AttributeValue::Exprloc(expr)) = e.attr_value(gimli::DW_AT_location) else {
                        continue;
                    };
                    let bytes = expr.0.slice();
                    if bytes.len() != 9 || bytes[0] != 0x03 {
                        continue;
                    }
                    let address = u64::from_le_bytes(bytes[1..9].try_into().unwrap_or([0; 8]));
                    let Some(name) = cx.name(e) else { continue };
                    if let Some(ty) = cx.decl(&mut out, cx.type_of(e), "", 0) {
                        out.globals.entry(address).or_insert((name, ty));
                    }
                }
                _ => {}
            }
            cx.define_pending(&mut out);
        }
    }
    // types.h
    let mut types = String::from("/* From the DWARF of the -g build (dwarf_project). */\n\n");
    for t in &out.typedefs {
        types.push_str(t);
        types.push('\n');
    }
    types.push('\n');
    for e in out.enums.values() {
        types.push_str(e);
        types.push('\n');
    }
    types.push('\n');
    for r in out.records.values() {
        types.push_str(r);
        types.push_str("\n\n");
    }
    let mut annotations = String::new();
    let q = |s: &str| fd_pipeline::fd_project::json::quote(s);
    for (va, (name, sig)) in &out.funcs {
        let _ = write!(annotations, "{{\"func\":\"{va:#x}\",\"name\":{}", q(name));
        if let Some(sig) = sig {
            let _ = write!(annotations, ",\"sig\":{}", q(sig));
        }
        annotations.push_str(",\"by\":\"dwarf\"}\n");
    }
    for (va, (name, ty)) in &out.globals {
        let _ = writeln!(
            annotations,
            "{{\"global\":\"{va:#x}\",\"name\":{},\"type\":{},\"by\":\"dwarf\"}}",
            q(name),
            q(ty)
        );
    }
    let dir = std::path::Path::new(dir);
    std::fs::write(dir.join("types.h"), types).expect("write types.h");
    std::fs::write(dir.join("annotations.jsonl"), annotations).expect("write annotations.jsonl");
    eprintln!(
        "{} functions ({} without a prototype: clones or types the dialect cannot say), {} globals, {} structures and unions, {} enums, {} typedefs; {} members or types left out",
        out.funcs.len(),
        skipped_sigs,
        out.globals.len(),
        out.records.len(),
        out.enums.len(),
        out.typedefs.len(),
        out.skipped_types
    );
}

/// The sections of an ELF64 little-endian file: (name, bytes).
fn elf_sections(file: &[u8]) -> Vec<(String, &[u8])> {
    let u16_at = |o: usize| u16::from_le_bytes([file[o], file[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(file[o..o + 4].try_into().unwrap_or([0; 4])) as usize;
    let u64_at = |o: usize| u64::from_le_bytes(file[o..o + 8].try_into().unwrap_or([0; 8])) as usize;
    let (shoff, shentsize, shnum, shstrndx) = (u64_at(0x28), u16_at(0x3a), u16_at(0x3c), u16_at(0x3e));
    let header = |i: usize| shoff + i * shentsize;
    let strtab = u64_at(header(shstrndx) + 0x18);
    (0..shnum)
        .map(|i| {
            let h = header(i);
            let name_at = strtab + u32_at(h);
            let end = file[name_at..].iter().position(|&b| b == 0).map_or(name_at, |p| name_at + p);
            let name = String::from_utf8_lossy(&file[name_at..end]).into_owned();
            let (offset, size) = (u64_at(h + 0x18), u64_at(h + 0x20));
            let bytes = if u32_at(h + 4) == 8 { &[][..] } else { &file[offset..offset + size] };
            (name, bytes)
        })
        .collect()
}
