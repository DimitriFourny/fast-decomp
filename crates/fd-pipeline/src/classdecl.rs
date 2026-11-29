//! The class layouts of `types.h` (CLASSES.md part 2): one structure per class of the class
//! model, built from the merged structures of every function whose `this` (or a value passed as
//! `this`) is the class, each field declared by the class that owns its bytes.
//!
//! **Ownership.** A field of class `C` at offset `o` belongs to `C`'s primary base `B` (its base
//! at offset 0) when `o` lies inside `B`'s extent: `B`'s object size when the class model knows
//! it, else the end of the fields `B` has (its own methods' evidence and what other classes
//! gave it). Fields move up to a fixpoint (each move can only grow a base's extent), so every
//! class derived from `B` sees the same fields of `B`. A field inside a base subobject at a
//! non-zero offset (multiple inheritance) is copied into that base's layout and kept in `C`'s,
//! where the base is an overlaid member (`C.B_base`). No field a function's text uses is ever
//! dropped: a field beyond the class's known size is counted (it measures how wrong a size or
//! an ownership is) and kept.
//!
//! **Declarations.** A class's own members are a macro (`FD_FIELDS_Control`) that starts with
//! its primary base's, so a derived structure contains its bases at their offsets and field
//! names stay short and the same along the chain (`ctl->f0x18_64`); the vtable pointer is the
//! structure's first member, typed with the class's own vtable type (`ctl->vt->vf35`), whose
//! slots are again a macro chain (`FD_SLOTS_Control`). Packed structures, explicit padding and a
//! size assertion keep every member byte-exact (TYPES.md section 4).

use std::fmt::Write;

use fd_analysis::types::unify::{MergedField, TypeTable};
use fd_analysis::types::{Kind, Records, field_name};
use fd_classes::{ClassId, ClassIndex};

use crate::classtypes::ClassTypes;
use crate::facts::struct_name;

/// Bound of the ownership fixpoint (a field moves up at most the depth of the chain).
const MAX_ROUNDS: usize = 64;

/// What the class layouts hold, for the statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClassLayoutStats {
    /// Classes with at least one field.
    pub classes: u64,
    /// Fields declared by their owning class.
    pub fields: u64,
    /// Fields that moved to a base (its bytes are the base's).
    pub moved: u64,
    /// Fields copied into a base subobject at a non-zero offset (multiple inheritance).
    pub copied: u64,
    /// Fields that end beyond the class's known size (`likely`): wrong sizes or ownership.
    pub beyond_size: u64,
    /// Fields declared as pointers to a class (the class flow).
    pub pointer_fields: u64,
}

/// One field of a class layout, at an offset relative to the class.
#[derive(Clone, Copy, Debug)]
struct ClassField {
    offset: u32,
    bits: u16,
    kind: Kind,
    float: bool,
    /// The merged structure it points to (index into `TypeTable::structs`).
    pointee: Option<u32>,
}

impl ClassField {
    fn end(&self) -> u32 {
        self.offset + u32::from(self.bits / 8)
    }
}

/// Per class: its fields (sorted by offset and width) and its known size.
struct Layouts {
    own: Vec<Vec<ClassField>>,
    size: Vec<Option<u32>>,
    /// Per class, from the last [`Layouts::measure`]: where its macro of members ends.
    ends: Vec<u32>,
}

impl Layouts {
    /// Which of class `c`'s fields its macro holds (the others lie beyond its known size: they
    /// are declared in its own structure only, so that derived classes start at the size), and
    /// where the macro ends, its members starting at `start`.
    fn split(&self, c: ClassId, start: u32) -> (usize, u32) {
        let size = self.size[c.index()];
        let mut end = start.max(size.unwrap_or(0));
        let mut count = 0;
        // Sorted by offset: a field that starts inside the size belongs to the macro (one that
        // straddles the size extends it).
        for f in &self.own[c.index()] {
            // (Only a field that starts inside the size: straddlers do not chain.)
            if size.is_some_and(|size| f.offset >= size.max(start)) {
                break;
            }
            end = end.max(f.end());
            count += 1;
        }
        (count, end)
    }

    /// `ends` for every class, bases first (`order`).
    fn measure(&mut self, types: &ClassTypes, order: &[ClassId]) {
        for &c in order {
            let start = self.region_start(types, c);
            let (_, end) = self.split(c, start);
            self.ends[c.index()] = end;
        }
    }

    /// Where class `c`'s own members start: after its primary base's macro.
    fn region_start(&self, types: &ClassTypes, c: ClassId) -> u32 {
        let vptr = if types.is_polymorphic(c) { 8 } else { 0 };
        types.primary_base(c).map_or(vptr, |b| self.ends[b.index()].max(vptr))
    }

    /// The size of class `c`'s structure: its macro, its fields beyond its size, its base
    /// subobjects at other offsets.
    fn struct_size(&self, types: &ClassTypes, c: ClassId, depth: usize) -> u32 {
        let mut size = self.ends[c.index()];
        size = size.max(self.own[c.index()].iter().map(ClassField::end).max().unwrap_or(0));
        if depth < 8 {
            for o in types.overlays(c) {
                size = size.max(o.offset.saturating_add(self.struct_size(types, o.class, depth + 1)));
            }
        }
        size
    }

    fn add(list: &mut Vec<ClassField>, f: ClassField) -> bool {
        match list.binary_search_by_key(&(f.offset, f.bits), |g| (g.offset, g.bits)) {
            Ok(i) => {
                let g = &mut list[i];
                if g.kind != f.kind {
                    g.kind = if g.kind == Kind::Unknown { f.kind } else { Kind::Unknown };
                }
                g.float |= f.float;
                g.pointee = g.pointee.or(f.pointee);
                false
            }
            Err(i) => {
                list.insert(i, f);
                true
            }
        }
    }
}

/// Appends the class section of `types.h`: every class's vtable type and layout, bases first.
pub(crate) fn write_classes(
    out: &mut String,
    table: &TypeTable,
    classes: &ClassIndex,
    types: &ClassTypes,
    records: &Records,
    flow_fields: &[((u32, u32), ClassId)],
) -> ClassLayoutStats {
    let n = classes.classes().len();
    let mut stats = ClassLayoutStats::default();
    if n == 0 {
        return stats;
    }
    let mut layouts = Layouts {
        own: vec![Vec::new(); n],
        size: classes.ids().map(|c| classes.class(c).size).collect(),
        ends: classes.ids().map(|c| if types.is_polymorphic(c) { 8 } else { 0 }).collect(),
    };
    for st in &table.structs {
        let Some(c) = st.tag.class_id().filter(|&c| (c as usize) < n) else { continue };
        let list = &mut layouts.own[c as usize];
        let fields = table.struct_fields(st).iter();
        for f in fields.filter(|f| !types.overlaps_vptr(ClassId(c), f.offset, f.bits)) {
            Layouts::add(list, field_of(f));
        }
    }
    let order = topological(classes, types);
    attribute(&mut layouts, types, &order, &mut stats);
    let lanes = pointer_lanes(&layouts, types, flow_fields);
    stats.pointer_fields = lanes.iter().map(|l| l.len() as u64).sum();

    out.push_str(
        "/* C++ classes (CLASSES.md part 2; likely): each class's vtable type, then its layout. A \
         derived class contains its primary base's members (FD_FIELDS_<base>) at their offsets; \
         a base at another offset is the member <base>_base; fields beyond a class's known size \
         are declared in its own structure only. */\n\n",
    );
    for &c in &order {
        write_vtable_type(out, types, c);
    }
    out.push('\n');
    for &c in &order {
        write_layout(out, table, classes, types, records, &layouts, &lanes[c.index()], c, &mut stats);
    }
    stats
}

fn field_of(f: &MergedField) -> ClassField {
    ClassField { offset: f.offset, bits: f.bits, kind: f.kind, float: f.float, pointee: f.pointee }
}

/// Per class, the pointer fields the class flow gives a class (CLASSES.md part 2), (offset,
/// class) sorted: a flow field of `x` at `o` is the field at `o` that `x`'s chain declares (the
/// nearest class from `x` up whose own fields have 64 bits there), its class the join of what
/// the flow says of every class whose field it is.
fn pointer_lanes(
    layouts: &Layouts,
    types: &ClassTypes,
    flow_fields: &[((u32, u32), ClassId)],
) -> Vec<Vec<(u32, Option<ClassId>)>> {
    let mut lanes: Vec<Vec<(u32, Option<ClassId>)>> = vec![Vec::new(); layouts.own.len()];
    for &((x, o), v) in flow_fields {
        let mut at = Some(ClassId(x));
        for _ in 0..MAX_ROUNDS {
            let Some(a) = at.filter(|a| a.index() < layouts.own.len()) else { break };
            let own = &layouts.own[a.index()];
            // (A field beyond the class's known size is its own structure's only: no lane.)
            let inside = layouts.size[a.index()].is_none_or(|size| u64::from(o) + 8 <= u64::from(size));
            if own.binary_search_by_key(&(o, 64), |f| (f.offset, f.bits)).is_ok() {
                if !inside {
                    break;
                }
                let list = &mut lanes[a.index()];
                match list.iter_mut().find(|l| l.0 == o) {
                    Some(l) => l.1 = l.1.and_then(|w| crate::classflow::join(types, w, v)),
                    None => list.push((o, Some(v))),
                }
                break;
            }
            at = types.primary_base(a);
        }
    }
    for list in &mut lanes {
        list.retain(|l| l.1.is_some());
        list.sort_unstable_by_key(|l| l.0);
    }
    lanes
}

/// Classes with their bases first (primary bases and the bases of overlays), each once.
fn topological(classes: &ClassIndex, types: &ClassTypes) -> Vec<ClassId> {
    let n = classes.classes().len();
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);
    for root in classes.ids() {
        if state[root.index()] != 0 {
            continue;
        }
        // (class, its dependencies pushed)
        let mut stack = vec![(root, false)];
        while let Some((c, expanded)) = stack.pop() {
            if expanded {
                if state[c.index()] == 1 {
                    state[c.index()] = 2;
                    order.push(c);
                }
                continue;
            }
            if state[c.index()] != 0 {
                continue;
            }
            state[c.index()] = 1;
            stack.push((c, true));
            let deps = types.primary_base(c).into_iter().chain(types.overlays(c).iter().map(|o| o.class));
            for d in deps {
                if state[d.index()] == 0 {
                    stack.push((d, false));
                }
            }
        }
    }
    order
}

/// Moves each field to the class that owns its bytes, to a fixpoint: a field of `C` that starts
/// inside its primary base's macro belongs to the base; a field inside a base subobject at
/// another offset is copied into that base. Each round moves fields one level up and can only
/// grow a base's macro, so the result does not depend on the order of the classes.
fn attribute(layouts: &mut Layouts, types: &ClassTypes, order: &[ClassId], stats: &mut ClassLayoutStats) {
    // A base of unknown size owns what starts below the end of its own evidence (the fields
    // its own methods and objects show, and its bases'): the fields that move into it do not
    // extend that. (They did: one access wider than a member, a vector store over two of
    // them, reached past the end, the next field moved in, and so on through every derived
    // class. GZDoom's `DThinker`, 64 bytes, collected 280 fields of its 46 derived classes.)
    layouts.measure(types, order);
    let evidence = layouts.ends.clone();
    let limit_of = |layouts: &Layouts, b: ClassId| match layouts.size[b.index()] {
        Some(_) => layouts.ends[b.index()],
        None => layouts.ends[b.index()].min(evidence[b.index()]),
    };
    for _ in 0..MAX_ROUNDS {
        layouts.measure(types, order);
        let mut changed = false;
        for &c in order {
            if let Some(b) = types.primary_base(c) {
                let limit = limit_of(layouts, b);
                if layouts.own[c.index()].first().is_some_and(|f| f.offset < limit) {
                    let fields = std::mem::take(&mut layouts.own[c.index()]);
                    let (up, keep): (Vec<_>, Vec<_>) = fields.into_iter().partition(|f| f.offset < limit);
                    layouts.own[c.index()] = keep;
                    for f in up {
                        stats.moved += 1;
                        Layouts::add(&mut layouts.own[b.index()], f);
                    }
                    changed = true;
                }
            }
            for o in types.overlays(c) {
                let limit = limit_of(layouts, o.class);
                let inside: Vec<ClassField> = chain_fields(layouts, types, c)
                    .filter(|f| {
                        f.offset >= o.offset && f.offset - o.offset < limit && f.offset - o.offset >= 8
                    })
                    .map(|f| ClassField { offset: f.offset - o.offset, ..f })
                    .collect();
                for f in inside {
                    if !types.overlaps_vptr(o.class, f.offset, f.bits)
                        && Layouts::add(&mut layouts.own[o.class.index()], f)
                    {
                        stats.copied += 1;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    layouts.measure(types, order);
}

/// The fields of `c` and of its primary chain.
fn chain_fields<'l>(
    layouts: &'l Layouts,
    types: &ClassTypes,
    c: ClassId,
) -> impl Iterator<Item = ClassField> + 'l {
    let mut chain = Vec::new();
    let mut at = Some(c);
    for _ in 0..MAX_ROUNDS {
        let Some(x) = at else { break };
        chain.push(x);
        at = types.primary_base(x);
    }
    chain.into_iter().flat_map(move |x| layouts.own[x.index()].iter().copied())
}

/// `#define FD_SLOTS_C FD_SLOTS_B fn_t vf87; ...` and `struct C_vtbl { FD_SLOTS_C };`.
fn write_vtable_type(out: &mut String, types: &ClassTypes, c: ClassId) {
    let tag = types.tag(c);
    let count = types.slot_count(c);
    if !types.is_polymorphic(c) {
        return;
    }
    if count == 0 {
        let _ = writeln!(out, "struct {tag}_vtbl; /* no vtable of its own in the image */");
        return;
    }
    let inherited = types.slot_base(c);
    let _ = write!(out, "#define FD_SLOTS_{tag}");
    let from = match inherited {
        Some((b, k)) => {
            let _ = write!(out, " FD_SLOTS_{}", types.tag(b));
            k
        }
        None => 0,
    };
    for k in from..count {
        out.push_str(" \\\n    fn_t ");
        out.push_str(types.slot_name(c, k).unwrap_or("vf"));
        out.push(';');
    }
    let _ = writeln!(out, "\nstruct {tag}_vtbl {{ FD_SLOTS_{tag} }} __attribute__((packed));");
    let _ = writeln!(out, "_Static_assert(sizeof(struct {tag}_vtbl) == {}, \"\");", 8 * u64::from(count));
}

/// One class: the macro of its own members, then its structure.
#[allow(clippy::too_many_arguments)]
fn write_layout(
    out: &mut String,
    table: &TypeTable,
    classes: &ClassIndex,
    types: &ClassTypes,
    records: &Records,
    layouts: &Layouts,
    lanes: &[(u32, Option<ClassId>)],
    c: ClassId,
    stats: &mut ClassLayoutStats,
) {
    let tag = types.tag(c);
    let class = classes.class(c);
    let start = layouts.region_start(types, c);
    let (count, end) = layouts.split(c, start);
    let own = &layouts.own[c.index()];
    let (inside, beyond) = own.split_at(count.min(own.len()));
    if !own.is_empty() {
        stats.classes += 1;
        stats.fields += own.len() as u64;
    }
    if let Some(size) = layouts.size[c.index()] {
        stats.beyond_size += own.iter().filter(|f| f.end() > size).count() as u64;
    }
    let _ = write!(out, "/* class {}", class.name);
    match types.primary_base(c) {
        Some(b) => {
            let _ = write!(out, ": {} at +0", classes.class(b).name);
        }
        None => out.push_str(": no base at +0 known"),
    }
    for o in types.overlays(c) {
        let _ = write!(out, ", {} at +{:#x}", classes.class(o.class).name, o.offset);
    }
    match class.size {
        Some(size) => {
            let _ = write!(out, "; {size} bytes");
        }
        None => out.push_str("; size unknown"),
    }
    let _ = write!(out, "; {} own fields", own.len());
    if !beyond.is_empty() {
        let _ = write!(out, ", {} of them beyond its size", beyond.len());
    }
    out.push_str(" */\n");
    let _ = write!(out, "#define FD_FIELDS_{tag}");
    if let Some(b) = types.primary_base(c) {
        let _ = write!(out, " FD_FIELDS_{}", types.tag(b));
    }
    write_region(out, table, types, records, lanes, c, inside, start, end, "_pad", " \\\n", 1);
    out.push('\n');
    let overlays = types.overlays(c);
    let size = layouts.struct_size(types, c, 0);
    let vt = if types.is_polymorphic(c) { format!("struct {tag}_vtbl *vt; ") } else { String::new() };
    if overlays.is_empty() && beyond.is_empty() {
        let _ = writeln!(out, "struct {tag} {{ {vt}FD_FIELDS_{tag} }} __attribute__((packed));");
    } else {
        let _ = writeln!(out, "struct {tag} {{");
        out.push_str("    union {\n");
        let _ = writeln!(out, "        struct __attribute__((packed)) {{ {vt}FD_FIELDS_{tag} }};");
        if let Some(first) = beyond.first() {
            // Fields beyond the known size: this class's structure only (its derived classes
            // start their own members at the size).
            let at = layouts.size[c.index()].unwrap_or(first.offset).min(first.offset);
            let last = beyond.iter().map(ClassField::end).max().unwrap_or(at);
            let _ = write!(out, "        struct __attribute__((packed)) {{ uint8_t _beyond_size[{at}];");
            write_region(out, table, types, records, lanes, c, beyond, at, last, "_xpad", "\n", 3);
            out.push_str("\n        };\n");
        }
        for o in overlays {
            let _ = writeln!(
                out,
                "        struct __attribute__((packed)) {{ uint8_t _at_{name}[{}]; struct {} {name}; }};",
                o.offset,
                types.tag(o.class),
                name = types.overlay_name(o),
            );
        }
        out.push_str("    };\n} __attribute__((packed));\n");
    }
    let _ = writeln!(out, "_Static_assert(sizeof(struct {tag}) == {size}, \"\");\n");
}

/// The own members of a class from `start` to `end`: one sequence, or a union of sequences when
/// fields overlap, padded; each line ends the macro line.
#[allow(clippy::too_many_arguments)]
fn write_region(
    out: &mut String,
    table: &TypeTable,
    types: &ClassTypes,
    records: &Records,
    lanes: &[(u32, Option<ClassId>)],
    class: ClassId,
    fields: &[ClassField],
    start: u32,
    end: u32,
    pad: &str,
    newline: &str,
    indent: usize,
) {
    // Lanes: first fit of the fields (sorted by offset) into non-overlapping sequences.
    let mut lane_of = Vec::with_capacity(fields.len());
    let mut ends: Vec<u32> = Vec::new();
    for f in fields {
        match ends.iter().position(|&e| e <= f.offset) {
            Some(lane) => {
                lane_of.push(lane);
                ends[lane] = f.end();
            }
            None => {
                lane_of.push(ends.len());
                ends.push(f.end());
            }
        }
    }
    let line = |out: &mut String, depth: usize| {
        out.push_str(newline);
        for _ in 0..indent + depth {
            out.push_str("    ");
        }
    };
    if ends.len() <= 1 {
        write_lane(
            out,
            table,
            types,
            records,
            lanes,
            class,
            fields,
            &lane_of,
            0,
            start,
            end,
            (pad, 0),
            &line,
        );
        return;
    }
    line(out, 0);
    out.push_str("union {");
    for (lane, &own_end) in ends.iter().enumerate() {
        line(out, 1);
        out.push_str("struct __attribute__((packed)) {");
        let lane_end = if lane == 0 { end } else { own_end };
        write_lane(
            out,
            table,
            types,
            records,
            lanes,
            class,
            fields,
            &lane_of,
            lane,
            start,
            lane_end,
            (pad, 2),
            &line,
        );
        line(out, 1);
        out.push_str("};");
    }
    line(out, 0);
    out.push_str("};");
}

#[allow(clippy::too_many_arguments)]
fn write_lane(
    out: &mut String,
    table: &TypeTable,
    types: &ClassTypes,
    records: &Records,
    lanes: &[(u32, Option<ClassId>)],
    class: ClassId,
    fields: &[ClassField],
    lane_of: &[usize],
    lane: usize,
    start: u32,
    end: u32,
    (prefix, indent): (&str, usize),
    line: &dyn Fn(&mut String, usize),
) {
    let pad = |out: &mut String, at: u32, len: u32| {
        if len > 0 {
            line(out, indent);
            out.push_str("uint8_t ");
            out.push_str(prefix);
            if lane != 0 {
                let _ = write!(out, "{lane}");
            }
            let _ = write!(out, "_0x{at:x}[{len}];");
        }
    };
    let mut at = start;
    for (f, _) in fields.iter().zip(lane_of).filter(|&(_, &l)| l == lane) {
        pad(out, at, f.offset.saturating_sub(at));
        line(out, indent);
        let ty = match f.bits {
            8 => "uint8_t",
            16 => "uint16_t",
            32 => "uint32_t",
            128 => "uint128_t",
            _ => "uint64_t",
        };
        let float = f.float && matches!(f.bits, 32 | 64);
        // A pointer to a class by the class flow: a pointer member over the same bytes.
        let lane = (f.bits == 64 && !float)
            .then(|| lanes.binary_search_by_key(&f.offset, |l| l.0).ok().and_then(|i| lanes[i].1))
            .flatten();
        // The project's name of the field (a structure named like the class).
        let user = types.user_field(class, f.offset, f.bits);
        let float = float || user.is_some_and(|u| u.1.is_some());
        if float || lane.is_some() {
            out.push_str("union { ");
        }
        out.push_str(ty);
        out.push(' ');
        match user {
            Some((name, _)) => out.push_str(name),
            None => field_name(out, f.offset, f.bits),
        }
        out.push(';');
        if float {
            let flt = if f.bits == 32 { "float" } else { "double" };
            match user.and_then(|u| u.1) {
                Some(name) => {
                    let _ = write!(out, " {flt} {name}; }};");
                }
                None => {
                    let _ = write!(out, " {flt} f0x{:x}_f{}; }};", f.offset, f.bits);
                }
            }
        }
        if let Some(class) = lane {
            let _ = write!(out, " struct {} *f0x{:x}_p; }};", types.tag(class), f.offset);
        } else if let Some(p) = f.pointee.and_then(|p| table.structs.get(p as usize)) {
            out.push_str(" /* struct ");
            let library = p.tag.record().and_then(|r| records.get(r)).map(|r| r.name);
            let class = p.tag.class_id().map(|c| types.tag(ClassId(c)));
            struct_name(out, p.tag, library.or(class));
            out.push_str(" * */");
        } else if f.kind == Kind::Float && !float {
            out.push_str(if f.bits == 32 { " /* float */" } else { " /* double */" });
        } else if f.kind == Kind::Ptr {
            out.push_str(" /* pointer */");
        }
        at = at.max(f.end());
    }
    pad(out, at, end.saturating_sub(at));
}
