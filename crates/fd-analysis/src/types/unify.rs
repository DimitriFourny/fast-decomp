//! The whole-program structure merge (TYPES.md section 3), after the bottom-up pass.
//!
//! Every function contributes its views (a tag and the fields it accesses) and the pairs of tags
//! its values connect: a value with fields of its own that is passed to a callee's pointer
//! parameter or comes from a callee's pointer result (`merges`), calls inside a call-graph cycle
//! (`links`, resolved here against the callee's published shape). Those pairs are candidates;
//! union-find merges two structures only when their layouts are compatible: no field partially
//! overlaps another (a field inside a wider one is compatible: a byte test of a flags word), and
//! fields at one offset with one width agree in kind (pointer, float, integer). A merge unifies
//! the structures the same pointer field points to (Steensgaard), again under the same test. A
//! polymorphic parameter (a `free`-like function, a generic list) therefore does not glue the
//! structures of all its callers together: their layouts conflict.
//!
//! The candidates are processed in a fixed order, so the result is the same for any thread
//! count. Cost: each merge is linear in the two structures' fields (after sorting), and every tag
//! is merged at most once into another.

use std::collections::VecDeque;

use fd_core::Va;

use super::{Kind, Link, RESULT_SLOT, Tag, TypeShape, Types};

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
    pub kind: Kind,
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
                    kind: f.kind,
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
    pub kind: Kind,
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
    /// Candidate pairs (merges, resolved links, pointer fields) that merged two structures.
    pub merged: u32,
    /// Candidate pairs refused because the layouts conflict.
    pub refused: u32,
}

impl TypeTable {
    pub fn struct_fields(&self, s: &MergedStruct) -> &[MergedField] {
        self.fields.get(s.fields.0 as usize..(s.fields.0 + s.fields.1) as usize).unwrap_or(&[])
    }

    pub fn struct_aliases(&self, s: &MergedStruct) -> &[Tag] {
        self.aliases.get(s.aliases.0 as usize..(s.aliases.0 + s.aliases.1) as usize).unwrap_or(&[])
    }
}

/// A field of a component during the merge (`pointee` is a tag index).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CompField {
    offset: u32,
    bits: u16,
    kind: Kind,
    pointee: u32,
    name: Option<&'static str>,
}

const NO_TAG: u32 = u32::MAX;

impl CompField {
    fn end(&self) -> u64 {
        u64::from(self.offset) + u64::from(self.bits / 8)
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
    let mut candidates: Vec<(Tag, Tag)> = Vec::new();
    for r in &records {
        tags.extend(r.views.iter().map(|v| v.0));
        tags.extend(r.fields.iter().map(|f| f.pointee).filter(|t| !t.is_none()));
        candidates.extend(r.merges.iter().copied());
        stats.views += r.views.len() as u64;
        for link in &r.links {
            let Some(shape) = shape_of(link.callee) else { continue };
            let other =
                if link.slot == RESULT_SLOT { shape.result_tag } else { shape.tag(link.slot as usize) };
            if !other.is_none() && other != link.tag {
                candidates.push((link.tag, other));
            }
        }
    }
    for &(a, b) in &candidates {
        tags.push(a);
        tags.push(b);
    }
    tags.sort_unstable();
    tags.dedup();
    stats.tags = tags.len() as u32;
    let index = |tag: Tag| tags.binary_search(&tag).ok().map_or(NO_TAG, |i| i as u32);

    // Each tag's fields: the union of every view of it.
    let mut comp: Vec<Vec<CompField>> = vec![Vec::new(); tags.len()];
    for r in &records {
        let mut at = 0usize;
        for &(tag, count) in &r.views {
            if let Some(list) = comp.get_mut(index(tag) as usize) {
                for f in r.fields.iter().skip(at).take(count as usize) {
                    let pointee = index(f.pointee);
                    list.push(CompField {
                        offset: f.offset,
                        bits: f.bits,
                        kind: f.kind,
                        pointee,
                        name: f.name,
                    });
                }
            }
            at += count as usize;
        }
    }
    for list in comp.iter_mut() {
        normalize(list);
    }

    // The candidates in a fixed order, then the pointer fields their merges connect.
    candidates.sort_unstable();
    candidates.dedup();
    let mut queue: VecDeque<(u32, u32)> = candidates.iter().map(|&(a, b)| (index(a), index(b))).collect();
    let mut parent: Vec<u32> = (0..tags.len() as u32).collect();
    let mut merged = Vec::new();
    while let Some((a, b)) = queue.pop_front() {
        if a == NO_TAG || b == NO_TAG {
            continue;
        }
        let (ra, rb) = (super::infer::find(&mut parent, a), super::infer::find(&mut parent, b));
        if ra == rb {
            continue;
        }
        if !compatible(&comp[ra as usize], &comp[rb as usize]) {
            stats.refused += 1;
            continue;
        }
        stats.merged += 1;
        let (root, child) = if ra < rb { (ra, rb) } else { (rb, ra) };
        let child_fields = core::mem::take(&mut comp[child as usize]);
        let root_fields = core::mem::take(&mut comp[root as usize]);
        // Pointer fields at the same place point to one structure (both lists are sorted).
        let mut j = 0;
        for f in child_fields.iter() {
            while j < root_fields.len() && (root_fields[j].offset, root_fields[j].bits) < (f.offset, f.bits) {
                j += 1;
            }
            if let Some(g) = root_fields.get(j)
                && (g.offset, g.bits) == (f.offset, f.bits)
                && f.pointee != NO_TAG
                && g.pointee != NO_TAG
                && g.pointee != f.pointee
            {
                queue.push_back((g.pointee, f.pointee));
            }
        }
        merged.clear();
        merged.extend_from_slice(&root_fields);
        merged.extend_from_slice(&child_fields);
        normalize(&mut merged);
        comp[root as usize] = core::mem::take(&mut merged);
        merged = root_fields;
        parent[child as usize] = root;
    }

    // Components: the smallest tag (the root, since the smaller index wins) names it.
    let roots: Vec<u32> = (0..tags.len() as u32).map(|i| super::infer::find(&mut parent, i)).collect();
    let mut struct_of = vec![u32::MAX; tags.len()];
    let mut table = TypeTable::default();
    for (i, &root) in roots.iter().enumerate() {
        if root == i as u32 {
            struct_of[i] = table.structs.len() as u32;
            table.structs.push(MergedStruct { tag: tags[i], aliases: (0, 0), fields: (0, 0) });
        }
    }
    let mut members: Vec<(u32, u32)> =
        roots.iter().enumerate().map(|(i, &r)| (struct_of[r as usize], i as u32)).collect();
    members.sort_unstable();
    let mut m = 0;
    for s in 0..table.structs.len() {
        let start = table.aliases.len() as u32;
        while m < members.len() && members[m].0 as usize == s {
            let tag = tags[members[m].1 as usize];
            if tag != table.structs[s].tag {
                table.aliases.push(tag);
            }
            m += 1;
        }
        table.structs[s].aliases = (start, table.aliases.len() as u32 - start);
        let root = index(table.structs[s].tag) as usize;
        let f0 = table.fields.len() as u32;
        for f in comp.get(root).map_or(&[][..], |c| c) {
            let pointee = (f.pointee != NO_TAG).then(|| struct_of[roots[f.pointee as usize] as usize]);
            table.fields.push(MergedField {
                offset: f.offset,
                bits: f.bits,
                kind: f.kind,
                pointee,
                name: f.name,
            });
        }
        table.structs[s].fields = (f0, table.fields.len() as u32 - f0);
    }
    stats.structs = table.structs.len() as u32;
    stats.fields = table.fields.len() as u32;
    table.stats = stats;
    table
}

/// Sorts a field list and merges the entries of one place: kinds that disagree become unknown,
/// the smallest pointee and the first name are kept.
fn normalize(list: &mut Vec<CompField>) {
    list.sort_unstable_by_key(|f| (f.offset, f.bits, f.pointee));
    let mut out = 0;
    for i in 0..list.len() {
        let f = list[i];
        if out > 0 && list[out - 1].offset == f.offset && list[out - 1].bits == f.bits {
            let g = &mut list[out - 1];
            if g.kind == Kind::Unknown {
                g.kind = f.kind;
            } else if f.kind != Kind::Unknown && f.kind != g.kind {
                g.kind = Kind::Unknown;
            }
            if g.pointee == NO_TAG {
                g.pointee = f.pointee;
            }
            g.name = g.name.or(f.name);
        } else {
            list[out] = f;
            out += 1;
        }
    }
    list.truncate(out);
}

/// Two layouts can be one structure: every pair of overlapping fields is nested (one inside the
/// other), and fields at the same place agree in kind.
fn compatible(a: &[CompField], b: &[CompField]) -> bool {
    let (small, big) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    for f in small {
        // A field is at most 16 bytes: one starting 16 bytes or more before `f` ends before it.
        let from = big.partition_point(|g| u64::from(g.offset) + 16 <= u64::from(f.offset));
        for g in &big[from..] {
            if u64::from(g.offset) >= f.end() {
                break;
            }
            if g.end() <= u64::from(f.offset) {
                continue;
            }
            let nested =
                (g.offset <= f.offset && g.end() >= f.end()) || (f.offset <= g.offset && f.end() >= g.end());
            if !nested {
                return false;
            }
            let same = g.offset == f.offset && g.bits == f.bits;
            if same && g.kind != Kind::Unknown && f.kind != Kind::Unknown && g.kind != f.kind {
                return false;
            }
        }
    }
    true
}
