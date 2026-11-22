//! The whole-program structure merge (TYPES.md section 3), after the bottom-up pass.
//!
//! Bottom-up, a caller already adopts the tag of the structure its callee's pointer parameter
//! (or result) reaches, so most connected functions print one tag. What remains is merged here
//! with union-find over tags: a value that reached the structures of two callees (`merges`), calls
//! inside a call-graph cycle (`links`, resolved against the callee's published shape), and
//! pointer fields (Steensgaard: the structures one field of one structure points to are one).
//! The result is one declaration per component: the union of every function's fields, under the
//! smallest tag of the component, the other tags being aliases of it.
//!
//! Linear in the number of fields and tags, times the depth of pointer-field chains (bounded).

use fd_core::Va;

use super::{Link, RESULT_SLOT, Tag, TypeShape, Types};

/// Rounds of pointer-field unification over the whole program.
const FIELD_ROUNDS: u32 = 16;

/// What one function contributes, kept until the end of the run (compact, owned).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeRecord {
    /// (tag, number of fields): the function's views in order; their fields follow in `fields`.
    pub views: Vec<(Tag, u32)>,
    pub fields: Vec<RecordedField>,
    pub merges: Vec<(Tag, Tag)>,
    pub links: Vec<Link>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RecordedField {
    pub offset: u32,
    pub bits: u16,
    pub float: bool,
    pub pointee: Tag,
    pub name: Option<&'static str>,
}

impl TypeRecord {
    /// The record of a function's type facts; `None` when it has no structure at all.
    pub fn of(types: &Types) -> Option<TypeRecord> {
        if types.views.is_empty() && types.merges.is_empty() && types.links.is_empty() {
            return None;
        }
        let mut record = TypeRecord {
            views: Vec::with_capacity(types.views.len()),
            fields: Vec::with_capacity(types.fields.len()),
            merges: types.merges.clone(),
            links: types.links.clone(),
        };
        for view in &types.views {
            let fields = types.view_fields(view);
            record.views.push((view.tag, fields.len() as u32));
            for f in fields {
                let pointee =
                    f.pointee.and_then(|p| types.views.get(p as usize)).map_or(Tag::NONE, |v| v.tag);
                record.fields.push(RecordedField {
                    offset: f.offset,
                    bits: f.bits,
                    float: f.float,
                    pointee,
                    name: f.name,
                });
            }
        }
        Some(record)
    }
}

/// One merged structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergedStruct {
    /// The smallest tag of the component: the name it is declared under.
    pub tag: Tag,
    /// `TypeTable::aliases[..]`: the other tags of the component, sorted.
    pub aliases: (u32, u32),
    /// `TypeTable::fields[..]`, sorted by offset, then width.
    pub fields: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergedField {
    pub offset: u32,
    pub bits: u16,
    pub float: bool,
    /// The merged structure (index into `TypeTable::structs`) the field points to.
    pub pointee: Option<u32>,
    pub name: Option<&'static str>,
}

/// The program's structures after the merge.
#[derive(Clone, Debug, Default)]
pub struct TypeTable {
    pub structs: Vec<MergedStruct>,
    pub fields: Vec<MergedField>,
    pub aliases: Vec<Tag>,
    pub stats: UnifyStats,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnifyStats {
    /// Distinct tags the functions printed.
    pub tags: u32,
    /// Structures after the merge.
    pub structs: u32,
    /// Fields of the merged structures.
    pub fields: u32,
    /// Views (one per function and structure) that went in.
    pub views: u64,
    pub merges: u32,
    pub links_resolved: u32,
    pub field_rounds: u32,
}

impl TypeTable {
    pub fn struct_fields(&self, s: &MergedStruct) -> &[MergedField] {
        self.fields.get(s.fields.0 as usize..(s.fields.0 + s.fields.1) as usize).unwrap_or(&[])
    }

    pub fn struct_aliases(&self, s: &MergedStruct) -> &[Tag] {
        self.aliases.get(s.aliases.0 as usize..(s.aliases.0 + s.aliases.1) as usize).unwrap_or(&[])
    }

    /// The merged structure a tag belongs to.
    pub fn find(&self, tag: Tag) -> Option<&MergedStruct> {
        // Small tables: the structs are sorted by tag, aliases are looked up linearly only when
        // the tag is not a canonical one.
        if let Ok(i) = self.structs.binary_search_by_key(&tag, |s| s.tag) {
            return self.structs.get(i);
        }
        self.structs.iter().find(|s| self.struct_aliases(s).contains(&tag))
    }
}

/// Merges the records of every function (in any order: the result does not depend on it).
/// `shape_of(callee)` is the type shape a function published (to resolve links).
pub fn unify<'r>(
    records: impl IntoIterator<Item = &'r TypeRecord>,
    shape_of: impl Fn(Va) -> Option<TypeShape>,
) -> TypeTable {
    let records: Vec<&TypeRecord> = records.into_iter().collect();
    let mut stats = UnifyStats::default();
    // Every tag, sorted and distinct.
    let mut tags: Vec<Tag> = Vec::new();
    let mut resolved_links: Vec<(Tag, Tag)> = Vec::new();
    for r in &records {
        tags.extend(r.views.iter().map(|v| v.0));
        tags.extend(r.fields.iter().map(|f| f.pointee).filter(|t| !t.is_none()));
        for &(a, b) in &r.merges {
            tags.push(a);
            tags.push(b);
        }
        stats.views += r.views.len() as u64;
        for link in &r.links {
            let Some(shape) = shape_of(link.callee) else { continue };
            let other =
                if link.slot == RESULT_SLOT { shape.result_tag } else { shape.tag(link.slot as usize) };
            if !other.is_none() && other != link.tag {
                resolved_links.push((link.tag, other));
                tags.push(link.tag);
                tags.push(other);
            }
        }
    }
    tags.sort_unstable();
    tags.dedup();
    stats.tags = tags.len() as u32;
    let index = |tag: Tag| tags.binary_search(&tag).ok().map(|i| i as u32);
    let mut parent: Vec<u32> = (0..tags.len() as u32).collect();
    let union = |parent: &mut Vec<u32>, a: u32, b: u32| -> bool {
        let (ra, rb) = (super::infer::find(parent, a), super::infer::find(parent, b));
        if ra == rb {
            return false;
        }
        let (root, child) = if ra < rb { (ra, rb) } else { (rb, ra) };
        parent[child as usize] = root;
        true
    };
    for r in &records {
        for &(a, b) in &r.merges {
            if let (Some(a), Some(b)) = (index(a), index(b)) {
                stats.merges += u32::from(union(&mut parent, a, b));
            }
        }
    }
    for &(a, b) in &resolved_links {
        if let (Some(a), Some(b)) = (index(a), index(b)) {
            stats.links_resolved += u32::from(union(&mut parent, a, b));
        }
    }
    // All fields with their structure's tag index.
    let mut fields: Vec<(u32, RecordedField)> = Vec::new();
    for r in &records {
        let mut at = 0usize;
        for &(tag, count) in &r.views {
            let Some(t) = index(tag) else { continue };
            for f in r.fields.iter().skip(at).take(count as usize) {
                fields.push((t, *f));
            }
            at += count as usize;
        }
    }
    // Pointer fields: one field of one structure points to one structure.
    let mut keys: Vec<(u32, u32, u32)> = Vec::new();
    for _ in 0..FIELD_ROUNDS {
        keys.clear();
        for (t, f) in &fields {
            if let Some(p) = index(f.pointee) {
                keys.push((
                    super::infer::find(&mut parent, *t),
                    f.offset,
                    super::infer::find(&mut parent, p),
                ));
            }
        }
        keys.sort_unstable();
        let mut merged = false;
        for pair in keys.windows(2) {
            if pair[0].0 == pair[1].0 && pair[0].1 == pair[1].1 {
                merged |= union(&mut parent, pair[0].2, pair[1].2);
            }
        }
        if !merged {
            break;
        }
        stats.field_rounds += 1;
    }
    // Components: the smallest tag (the root, since the smaller index wins) names it.
    let roots: Vec<u32> = (0..tags.len() as u32).map(|i| super::infer::find(&mut parent, i)).collect();
    let mut struct_of = vec![u32::MAX; tags.len()];
    let mut table = TypeTable::default();
    // Roots in tag order, so structs are sorted by tag.
    for (i, &root) in roots.iter().enumerate() {
        if root == i as u32 {
            struct_of[i] = table.structs.len() as u32;
            table.structs.push(MergedStruct { tag: tags[i], aliases: (0, 0), fields: (0, 0) });
        }
    }
    // Aliases.
    let mut members: Vec<(u32, u32)> =
        roots.iter().enumerate().map(|(i, &r)| (struct_of[r as usize], i as u32)).collect();
    members.sort_unstable();
    for s in 0..table.structs.len() as u32 {
        let start = table.aliases.len() as u32;
        let first = members.partition_point(|m| m.0 < s);
        for m in members[first..].iter().take_while(|m| m.0 == s) {
            if tags[m.1 as usize] != table.structs[s as usize].tag {
                table.aliases.push(tags[m.1 as usize]);
            }
        }
        table.structs[s as usize].aliases = (start, table.aliases.len() as u32 - start);
    }
    // Fields: the union, merged per (offset, width).
    let mut merged: Vec<(u32, u32, u16, bool, Option<u32>, Option<&'static str>)> = fields
        .iter()
        .map(|(t, f)| {
            let s = struct_of[roots[*t as usize] as usize];
            let pointee = index(f.pointee).map(|p| struct_of[roots[p as usize] as usize]);
            (s, f.offset, f.bits, f.float, pointee, f.name)
        })
        .collect();
    merged.sort_unstable();
    let mut i = 0;
    while i < merged.len() {
        let (s, offset, bits, _, _, _) = merged[i];
        let mut field = MergedField { offset, bits, float: true, pointee: None, name: None };
        while i < merged.len() && merged[i].0 == s && merged[i].1 == offset && merged[i].2 == bits {
            field.float &= merged[i].3;
            field.pointee = field.pointee.or(merged[i].4);
            field.name = field.name.or(merged[i].5);
            i += 1;
        }
        let st = &mut table.structs[s as usize];
        if st.fields.1 == 0 {
            st.fields.0 = table.fields.len() as u32;
        }
        st.fields.1 += 1;
        table.fields.push(field);
    }
    stats.structs = table.structs.len() as u32;
    stats.fields = table.fields.len() as u32;
    table.stats = stats;
    table
}
