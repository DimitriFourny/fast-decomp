//! The declarations of the user's types as the decompiled text relies on them (TYPES.md section
//! 4, "Exactness"): every record packed, members at their exact offsets, gaps explicit, the size
//! asserted, and every scalar member declared with the unsigned integer type of its width (the
//! type the emitter reads and writes it as), its declared type in a comment; a `float` or
//! `double` member is a union of the integer lane (`speed_bits`) and the float (`speed`), so the
//! text reads `p->speed` where it wants a float. Fields the code accesses in the gaps between the
//! user's members (recovered, `f0x30_32`) are declared there, overlapping ones in union lanes.

use std::collections::HashSet;
use std::fmt::Write as _;

use super::{Origin, RecordId, Scalar, Type, TypeId, TypeStore, ident_of};

/// A recovered field to declare in a gap of a user record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GapField {
    pub offset: u64,
    pub bits: u16,
    /// `f0x30_32`.
    pub name: String,
    /// It has a float lane, `f0x30_f32` (some text reads it as a float).
    pub float: bool,
    /// A note (the structure a pointer field points to).
    pub comment: Option<String>,
}

/// The name of a float member's integer lane: `speed_bits`, unless a sibling has that name.
pub fn lane_name(name: &str, siblings: &[&str]) -> String {
    let mut candidate = format!("{name}_bits");
    let mut k = 2;
    while siblings.contains(&candidate.as_str()) {
        candidate = format!("{name}_bits{k}");
        k += 1;
    }
    candidate
}

/// Whether an access of `bits` at `offset` lies in a gap of record `id`: it overlaps no member.
pub fn in_gap(store: &TypeStore, id: RecordId, offset: u64, bits: u16) -> bool {
    let end = offset + u64::from(bits / 8).max(1);
    store.record(id).members.iter().all(|m| {
        let size = store.size_align(m.ty).map_or(0, |s| s.0);
        m.offset + size <= offset || end <= m.offset
    })
}

fn unsigned_of(bytes: u64) -> Option<&'static str> {
    Some(match bytes {
        1 => "uint8_t",
        2 => "uint16_t",
        4 => "uint32_t",
        8 => "uint64_t",
        16 => "uint128_t",
        _ => return None,
    })
}

fn indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("    ");
    }
}

/// The tag a record is declared under.
pub fn tag(store: &TypeStore, id: RecordId) -> String {
    let r = store.record(id);
    format!("{} {}", if r.is_union { "union" } else { "struct" }, ident_of(&r.name))
}

/// Appends the declarations of record `id` and of the named records it holds by value (each
/// once: `done`), with `gaps` declared in its own gaps. `gaps` must be sorted and lie in gaps
/// ([`in_gap`]); others are left out.
pub fn render(
    store: &TypeStore,
    id: RecordId,
    gaps: &[GapField],
    out: &mut String,
    done: &mut HashSet<RecordId>,
) {
    if !done.insert(id) {
        return;
    }
    // Records held by value first.
    let mut nested = Vec::new();
    for m in &store.record(id).members {
        by_value(store, m.ty, &mut nested, 0);
    }
    for n in nested {
        if n != id && !store.record(n).name.is_empty() {
            render(store, n, &[], out, done);
        }
    }
    let record = store.record(id);
    let size = super::layout::extent(store, id)
        .max(gaps.iter().map(|g| g.offset + u64::from(g.bits / 8)).max().unwrap_or(0));
    let fields = record.members.iter().filter(|m| matches!(m.origin, Origin::Field(_))).count();
    let _ = write!(out, "{} {{ /* user", tag(store, id));
    match (record.defined, fields) {
        (Some(loc), 0) => {
            let _ = write!(out, ": types.h:{}", loc.line);
        }
        (Some(loc), n) => {
            let _ =
                write!(out, ": types.h:{} and {n} field record{}", loc.line, if n == 1 { "" } else { "s" });
        }
        (None, n) => {
            let _ = write!(out, ": {n} field record{}, size not declared", if n == 1 { "" } else { "s" });
        }
    }
    let _ = writeln!(out, "; {size} bytes */");
    body(store, id, gaps, size, 1, out);
    let _ = writeln!(out, "}} __attribute__((packed));");
    let _ = writeln!(out, "_Static_assert(sizeof({}) == {size}, \"\");\n", tag(store, id));
}

/// The named records `ty` holds by value (arrays included).
fn by_value(store: &TypeStore, ty: TypeId, out: &mut Vec<RecordId>, depth: u32) {
    if depth > 32 {
        return;
    }
    match store.get(store.strip(ty)) {
        Type::Record(r) => {
            if store.record(*r).name.is_empty() {
                for m in &store.record(*r).members {
                    by_value(store, m.ty, out, depth + 1);
                }
            } else if !out.contains(r) {
                out.push(*r);
            }
        }
        Type::Array { of, .. } => by_value(store, *of, out, depth + 1),
        _ => {}
    }
}

/// The members of record `id` (and the gap fields) from offset 0 to `size`, at `level`.
fn body(store: &TypeStore, id: RecordId, gaps: &[GapField], size: u64, level: usize, out: &mut String) {
    let record = store.record(id);
    let names: Vec<&str> = record.members.iter().filter_map(|m| m.name.as_deref()).collect();
    if record.is_union {
        for m in &record.members {
            if m.offset == 0 {
                member(store, m, &names, level, out);
            } else {
                indent(out, level);
                out.push_str("struct __attribute__((packed)) {\n");
                indent(out, level + 1);
                let _ = writeln!(out, "uint8_t _at_0x{:x}[{}];", m.offset, m.offset);
                member(store, m, &names, level + 1, out);
                indent(out, level);
                out.push_str("};\n");
            }
        }
        return;
    }
    let mut members: Vec<&super::Member> = record.members.iter().collect();
    members.sort_by_key(|m| m.offset);
    let mut at = 0u64;
    let mut g = 0usize;
    for m in members.iter().copied().chain(std::iter::once(&SENTINEL)) {
        let start = if std::ptr::eq(m, &SENTINEL) { size } else { m.offset };
        if start > at {
            // The gap [at, start): its recovered fields, else padding.
            let begin = g;
            while g < gaps.len() && gaps[g].offset < start {
                g += 1;
            }
            let inside: Vec<&GapField> = gaps[begin..g]
                .iter()
                .filter(|f| f.offset >= at && f.offset + u64::from(f.bits / 8) <= start)
                .collect();
            gap(at, start, &inside, level, out);
            at = start;
        }
        if std::ptr::eq(m, &SENTINEL) {
            break;
        }
        member(store, m, &names, level, out);
        at = at.max(m.offset + store.size_align(m.ty).map_or(0, |s| s.0));
    }
}

/// The end of the member list (a sentinel compared by address).
static SENTINEL: super::Member = super::Member {
    name: None,
    ty: TypeId(0),
    offset: 0,
    explicit: None,
    origin: Origin::Field(0),
    comment: None,
};

fn pad(out: &mut String, level: usize, lane: usize, at: u64, len: u64) {
    if len > 0 {
        indent(out, level);
        if lane == 0 {
            let _ = writeln!(out, "uint8_t _pad_0x{at:x}[{len}];");
        } else {
            let _ = writeln!(out, "uint8_t _pad{lane}_0x{at:x}[{len}];");
        }
    }
}

/// A gap from `start` to `end` with the recovered fields inside it.
fn gap(start: u64, end: u64, fields: &[&GapField], level: usize, out: &mut String) {
    // Lanes: first fit of the fields (sorted by offset) into non-overlapping sequences.
    let mut lane_of = Vec::with_capacity(fields.len());
    let mut ends: Vec<u64> = Vec::new();
    for f in fields {
        let stop = f.offset + u64::from(f.bits / 8);
        match ends.iter().position(|&e| e <= f.offset) {
            Some(l) => {
                lane_of.push(l);
                ends[l] = stop;
            }
            None => {
                lane_of.push(ends.len());
                ends.push(stop);
            }
        }
    }
    let lane = |out: &mut String, l: usize, level: usize, until: u64| {
        let mut at = start;
        for (f, _) in fields.iter().zip(&lane_of).filter(|&(_, &k)| k == l) {
            pad(out, level, l, at, f.offset - at);
            gap_field(f, level, out);
            at = f.offset + u64::from(f.bits / 8);
        }
        pad(out, level, l, at, until.saturating_sub(at));
    };
    if ends.len() <= 1 {
        lane(out, 0, level, end);
        return;
    }
    indent(out, level);
    out.push_str("union {\n");
    for (l, &stop) in ends.iter().enumerate() {
        indent(out, level + 1);
        out.push_str("struct __attribute__((packed)) {\n");
        lane(out, l, level + 2, if l == 0 { end } else { stop });
        indent(out, level + 1);
        out.push_str("};\n");
    }
    indent(out, level);
    out.push_str("};\n");
}

fn gap_field(f: &GapField, level: usize, out: &mut String) {
    indent(out, level);
    let ty = unsigned_of(u64::from(f.bits / 8)).unwrap_or("uint64_t");
    if f.float && matches!(f.bits, 32 | 64) {
        let float = if f.bits == 32 { "float" } else { "double" };
        let _ = write!(out, "union {{ {ty} {}; {float} f0x{:x}_f{}; }};", f.name, f.offset, f.bits);
    } else {
        let _ = write!(out, "{ty} {};", f.name);
    }
    out.push_str(" /* recovered");
    if let Some(c) = &f.comment {
        out.push_str(": ");
        out.push_str(c);
    }
    out.push_str(" */\n");
}

/// One user member in the emitter's form.
fn member(store: &TypeStore, m: &super::Member, siblings: &[&str], level: usize, out: &mut String) {
    let name = m.name.as_deref().unwrap_or("");
    let comment =
        m.comment.as_deref().map(|c| format!(" /* {} */", c.replace("*/", "* /"))).unwrap_or_default();
    let stripped = store.strip(m.ty);
    // Arrays: their dimensions and element type.
    let mut dims = Vec::new();
    let mut elem = stripped;
    while let Type::Array { of, count } = store.get(elem) {
        dims.push(*count);
        elem = store.strip(*of);
        if dims.len() > 16 {
            break;
        }
    }
    let suffix: String = dims
        .iter()
        .map(|d| match d {
            Some(n) => format!("[{n}]"),
            None => "[]".to_string(),
        })
        .collect();
    indent(out, level);
    match store.get(elem) {
        Type::Record(r) => {
            let inner = store.record(*r);
            if inner.name.is_empty() {
                out.push_str(if inner.is_union { "union {\n" } else { "struct __attribute__((packed)) {\n" });
                body(store, *r, &[], super::layout::extent(store, *r), level + 1, out);
                indent(out, level);
                let _ = writeln!(out, "}}{}{name}{suffix};{comment}", if name.is_empty() { "" } else { " " });
            } else {
                let _ = writeln!(out, "{} {name}{suffix};{comment}", tag(store, *r));
            }
        }
        _ => {
            let bytes = store.size_align(elem).map_or(0, |s| s.0);
            let declared = store.declare(m.ty, "");
            match (store.scalar(elem), unsigned_of(bytes)) {
                (Some(Scalar::Float { bits }), Some(ty)) if dims.is_empty() => {
                    let lane = lane_name(name, siblings);
                    let float = if bits == 32 { "float" } else { "double" };
                    let _ = writeln!(out, "union {{ {ty} {lane}; {float} {name}; }};{comment}");
                }
                (Some(_), Some(ty)) => {
                    let note = if declared == format!("{ty}{suffix}") {
                        String::new()
                    } else {
                        format!(" /* {declared} */")
                    };
                    let _ = writeln!(out, "{ty} {name}{suffix};{note}{comment}");
                }
                _ => {
                    // No scalar of a C width (`long double`, a function pointer is a scalar):
                    // its bytes.
                    let total = store.size_align(m.ty).map_or(0, |s| s.0);
                    let _ = writeln!(out, "uint8_t {name}[{total}]; /* {declared} */{comment}");
                }
            }
        }
    }
}

/// The C declaration of an enum (its constants are what the text prints).
pub fn render_enum(store: &TypeStore, id: super::EnumId, out: &mut String) {
    let e = store.enumeration(id);
    let _ = write!(out, "enum {} {{", ident_of(&e.name));
    if e.flags {
        out.push_str(" /* flags */");
    }
    out.push('\n');
    for (name, value) in &e.values {
        let _ = writeln!(out, "    {name} = {},", literal(*value));
    }
    out.push_str("};\n\n");
}

/// A value as a C constant that has it in an `enum` (gnu17 allows enumerators beyond `int`).
pub fn literal(value: i128) -> String {
    if (i128::from(i32::MIN)..=i128::from(i32::MAX)).contains(&value) {
        format!("{value}")
    } else if value < 0 {
        format!("{value}LL")
    } else {
        format!("{value:#x}ULL")
    }
}

#[cfg(test)]
mod tests {
    use super::super::layout::finish;
    use super::super::parse::parse_header;
    use super::super::{Abi, TypeStore};
    use super::*;

    #[test]
    fn exact_declarations() {
        let mut s = TypeStore::new(Abi::SysV);
        let p = parse_header(
            "struct V { float x, y; };\nenum Color { RED = 1 };\nstruct Player @size(0x40) {\n  int32_t id;\n  struct V pos;\n  enum Color color;\n  struct Player *next @ 0x18;\n  double speed;\n  char name[8] @ 0x30;\n  union { uint16_t w; uint8_t b[2]; };\n};",
            &mut s,
        );
        assert!(p.is_empty(), "{p:?}");
        assert!(finish(&mut s).is_empty());
        let id = s.record_by_name("Player").unwrap();
        let gaps = [
            GapField { offset: 0x10, bits: 32, name: "f0x10_32".into(), float: false, comment: None },
            GapField { offset: 0x12, bits: 16, name: "f0x12_16".into(), float: false, comment: None },
            GapField { offset: 0x38, bits: 64, name: "f0x38_64".into(), float: true, comment: None },
        ];
        let mut out = String::new();
        render(&s, id, &gaps, &mut out, &mut HashSet::new());
        let expected = "\
struct V { /* user: types.h:1; 8 bytes */
    union { uint32_t x_bits; float x; };
    union { uint32_t y_bits; float y; };
} __attribute__((packed));
_Static_assert(sizeof(struct V) == 8, \"\");

struct Player { /* user: types.h:3; 64 bytes */
    uint32_t id; /* int32_t */
    struct V pos;
    uint32_t color; /* enum Color */
    union {
        struct __attribute__((packed)) {
            uint32_t f0x10_32; /* recovered */
            uint8_t _pad_0x14[4];
        };
        struct __attribute__((packed)) {
            uint8_t _pad1_0x10[2];
            uint16_t f0x12_16; /* recovered */
        };
    };
    uint64_t next; /* struct Player * */
    union { uint64_t speed_bits; double speed; };
    uint8_t _pad_0x28[8];
    uint8_t name[8]; /* char[8] */
    union {
        uint16_t w;
        uint8_t b[2];
    };
    uint8_t _pad_0x3a[6];
} __attribute__((packed));
_Static_assert(sizeof(struct Player) == 64, \"\");

";
        assert_eq!(out, expected);
        // f0x38_64 overlaps the union at 0x38: not declared.
        assert!(!in_gap(&s, id, 0x38, 64));
        assert!(in_gap(&s, id, 0x3a, 32));
    }
}
