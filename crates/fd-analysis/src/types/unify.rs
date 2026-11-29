//! The whole-program structure merge (TYPES.md section 3), after the bottom-up pass.
//!
//! Every function contributes its views (a tag and the fields it accesses) and the pairs of tags
//! its values connect: a value with fields of its own that is passed to a callee's pointer
//! parameter or comes from a callee's pointer result (`merges`), calls inside a call-graph cycle
//! (`links`, resolved here against the callee's published shape). Those pairs are candidates;
//! union-find merges two structures only when their layouts are compatible: no field partially
//! overlaps another (a field inside a wider integer one is compatible: a byte test of a flags
//! word; inside a pointer or a float it is not), and
//! fields at one offset with one width agree in kind (pointer, float, integer), and they share a
//! field (or one has none: a value only passed on). A merge unifies
//! the structures the same pointer field points to (Steensgaard), again under the same test. A
//! polymorphic parameter (a `free`-like function, a generic list) therefore does not glue the
//! structures of all its callers together: their layouts conflict.
//!
//! The candidates are processed in a fixed order, so the result is the same for any thread
//! count. Cost: a merge moves the smaller structure's fields into the larger one's ordered map
//! (union by size), so each field moves at most `log n` times: `O(n log² n)` in all.

use std::collections::{BTreeMap, VecDeque};

use fd_core::Va;
use rayon::prelude::*;

use super::{Kind, Link, ObjectKey, ObjectPass, RESULT_SLOT, Tag, TypeShape, Types};

/// What one function contributes, kept until the end of the run (compact, owned).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeRecord {
    /// (tag, number of fields): the function's views in order; their fields follow in `fields`.
    pub views: Vec<(Tag, u32)>,
    pub fields: Vec<RecordedField>,
    pub merges: Vec<(Tag, Tag)>,
    pub links: Vec<Link>,
    pub passes: Vec<ObjectPass>,
    /// `Types::first_role`.
    pub first_role: u8,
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
        if types.views.is_empty()
            && types.merges.is_empty()
            && types.links.is_empty()
            && types.passes.is_empty()
        {
            return None;
        }
        let mut record = TypeRecord {
            views: Vec::with_capacity(types.views.len()),
            fields: Vec::with_capacity(types.fields.len()),
            merges: types.merges.clone(),
            links: types.links.clone(),
            passes: types.passes.clone(),
            first_role: types.first_role,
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
    /// Some function reads or writes the field as a float (its declaration has a float member).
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
    /// (tag, the name of its group), sorted by tag, for the tags that are not their group's
    /// name: the tags that name one object type by direct evidence (TYPES.md section 3b).
    pub groups: Vec<(Tag, Tag)>,
    /// The functions whose first parameter has no structure of its own and whose callers all
    /// pass objects of one group there (its name), by address.
    pub by_callers: Vec<(Va, Tag)>,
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
    /// Candidate pairs refused because they would make two classes one structure.
    pub refused_classes: u32,
    /// Pairs of callees that receive one global object or one member object as their first
    /// argument (merged without a field in common).
    pub object_pairs: u32,
    /// Structures that take unrelated ones (their candidate pairs are left out).
    pub polymorphic: u32,
    /// Candidate pairs left out for them.
    pub polymorphic_pairs: u32,
}

impl TypeTable {
    pub fn struct_fields(&self, s: &MergedStruct) -> &[MergedField] {
        self.fields.get(s.fields.0 as usize..(s.fields.0 + s.fields.1) as usize).unwrap_or(&[])
    }

    /// The name of the group of `tag` (itself when it is alone or names its group).
    pub fn group(&self, tag: Tag) -> Tag {
        self.groups.binary_search_by_key(&tag, |g| g.0).map_or(tag, |at| self.groups[at].1)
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
    float: bool,
    pointee: u32,
    name: Option<&'static str>,
}

const NO_TAG: u32 = u32::MAX;

impl CompField {
    fn end(&self) -> u64 {
        u64::from(self.offset) + u64::from(self.bits / 8)
    }
}

/// What a chunk of records contributes before the merge: tags, candidate pairs, views, the
/// objects passed as first arguments.
type Contribution = (Vec<Tag>, Vec<(Tag, Tag)>, u64, Vec<Pass>);

/// An object passed as the first argument of `callee`, whose first parameter has the structure
/// `tag` (or none).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Pass {
    key: Key,
    tag: Tag,
    callee: Va,
}

/// [`ObjectKey`] for the whole program: a frame object is one function's (its record's).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Frame(u32, i32),
    Global(Va),
    Member(Tag, u32),
    Struct(Tag),
}

/// A structure whose candidate partners conflict with it or with each other this many times
/// takes unrelated structures (a `memset`, a container's element function, a value that holds
/// several types): none of its pairs is a merge. Measured in TYPES.md section 3b.
const POLYMORPHIC_CONFLICTS: u32 = 4;

/// Rounds of the member objects' pairs (a merge can make two member objects one).
const MEMBER_ROUNDS: usize = 4;

/// Records per task of the parallel parts (their results are put together in record order).
const CHUNK: usize = 2048;

/// Merges the records of every function (in any order: the result does not depend on it).
/// `shape_of(callee)` is the type shape a function published (to resolve links). Runs on the
/// current `rayon` pool.
pub fn unify<'r>(
    records: impl IntoIterator<Item = &'r TypeRecord>,
    shape_of: impl Fn(Va) -> Option<TypeShape> + Sync,
) -> TypeTable {
    unify_classes(records, shape_of, |_| None)
}

/// [`unify`] with the known sizes of the C++ classes (`class_size(id)`; CLASSES.md section 13):
/// a structure that is no class joins a class's component only when its fields end inside the
/// class's known size, or, for a class of unknown size, inside what the class's own views
/// show. (An object typed with a class is passed to functions that use it as a more derived
/// one: their structures are not the class's.)
pub fn unify_classes<'r>(
    records: impl IntoIterator<Item = &'r TypeRecord>,
    shape_of: impl Fn(Va) -> Option<TypeShape> + Sync,
    class_size: impl Fn(u32) -> Option<u32>,
) -> TypeTable {
    let records: Vec<&TypeRecord> = records.into_iter().collect();
    let mut stats = UnifyStats::default();
    // Every tag, sorted and distinct; the candidate pairs (sorted below).
    let parts: Vec<Contribution> = records
        .par_chunks(CHUNK)
        .enumerate()
        .map(|(c, chunk)| {
            let (mut tags, mut candidates, mut views) = (Vec::new(), Vec::new(), 0u64);
            let mut passes = Vec::new();
            for (k, r) in chunk.iter().enumerate() {
                for pass in &r.passes {
                    let key = match pass.key {
                        ObjectKey::Frame(offset) => Key::Frame((c * CHUNK + k) as u32, offset),
                        ObjectKey::Global(va) => Key::Global(va),
                        ObjectKey::Member { tag, offset } => Key::Member(tag, offset),
                        ObjectKey::Struct(tag) => Key::Struct(tag),
                    };
                    let tag = shape_of(pass.callee).map_or(Tag::NONE, |shape| shape.tag(0));
                    if !tag.is_none() {
                        tags.push(tag);
                    }
                    passes.push(Pass { key, tag, callee: pass.callee });
                }
                tags.extend(r.views.iter().map(|v| v.0));
                tags.extend(r.fields.iter().map(|f| f.pointee).filter(|t| !t.is_none()));
                candidates.extend(r.merges.iter().copied());
                views += r.views.len() as u64;
                for link in &r.links {
                    let Some(shape) = shape_of(link.callee) else { continue };
                    let other = if link.slot == RESULT_SLOT {
                        shape.result_tag
                    } else {
                        shape.tag(link.slot as usize)
                    };
                    if !other.is_none() && other != link.tag {
                        candidates.push((link.tag, other));
                    }
                }
            }
            (tags, candidates, views, passes)
        })
        .collect();
    let mut tags: Vec<Tag> = Vec::new();
    let mut candidates: Vec<(Tag, Tag)> = Vec::new();
    let mut passes: Vec<Pass> = Vec::new();
    for (t, c, views, p) in parts {
        tags.extend(t);
        candidates.extend(c);
        passes.extend(p);
        stats.views += views;
    }
    passes.par_sort_unstable();
    passes.dedup();
    // Two callees that receive one global object: one structure (the object is the evidence:
    // their layouts need no field in common). Likewise one object of a frame, as candidates.
    let mut objects: Vec<(Tag, Tag)> = Vec::new();
    for group in passes.chunk_by(|a, b| a.key == b.key) {
        if !matches!(group[0].key, Key::Frame(..) | Key::Global(_)) {
            continue;
        }
        let mut typed = group.iter().map(|p| p.tag).filter(|t| !t.is_none());
        let Some(first) = typed.next() else { continue };
        let pairs = typed.filter(|&t| t != first).map(|tag| (first, tag));
        match group[0].key {
            // A frame slot holds different objects over time (a compiler reuses the slots of
            // temporaries): its callees are one structure only like any candidates, with a
            // field in common.
            Key::Frame(..) => candidates.extend(pairs),
            _ => objects.extend(pairs),
        }
    }
    objects.sort_unstable();
    objects.dedup();
    for &(a, b) in &candidates {
        tags.push(a);
        tags.push(b);
    }
    tags.par_sort_unstable();
    tags.dedup();
    stats.tags = tags.len() as u32;
    let index = |tag: Tag| tags.binary_search(&tag).ok().map_or(NO_TAG, |i| i as u32);

    // Each tag's fields: the union of every view of it, in record order (the lookups in
    // parallel), each list then sorted and merged.
    let found: Vec<Vec<(u32, CompField)>> = records
        .par_chunks(CHUNK)
        .map(|chunk| {
            let mut out = Vec::new();
            for r in chunk {
                let mut at = 0usize;
                for &(tag, count) in &r.views {
                    let list = index(tag);
                    if list != NO_TAG {
                        for f in r.fields.iter().skip(at).take(count as usize) {
                            out.push((
                                list,
                                CompField {
                                    offset: f.offset,
                                    bits: f.bits,
                                    kind: f.kind,
                                    float: f.kind == Kind::Float,
                                    pointee: index(f.pointee),
                                    name: f.name,
                                },
                            ));
                        }
                    }
                    at += count as usize;
                }
            }
            out
        })
        .collect();
    let mut comp: Vec<Vec<CompField>> = vec![Vec::new(); tags.len()];
    for (list, field) in found.into_iter().flatten() {
        comp[list as usize].push(field);
    }
    comp.par_iter_mut().for_each(normalize);

    // Per class tag: where its layout ends, as far as known (its size, else the end of its own
    // views' fields); fixed before the merges, so that their order does not matter.
    let class_end: Vec<u64> =
        tags.iter()
            .zip(&comp)
            .map(|(t, fields)| match t.class_id() {
                Some(c) => class_size(c)
                    .map_or_else(|| fields.iter().map(CompField::end).max().unwrap_or(0), u64::from),
                None => 0,
            })
            .collect();
    // Per component (at its root): its fields by place. A merge moves the smaller component's
    // fields into the larger one's map, so a field moves O(log n) times.
    let mut maps: Vec<Fields> = comp.into_iter().map(Fields::List).collect();
    // The smallest tag of each component (its name).
    let mut least: Vec<u32> = (0..tags.len() as u32).collect();

    // The candidates in a fixed order, then the pointer fields their merges connect.
    candidates.sort_unstable();
    candidates.dedup();
    let polymorphic = polymorphic(&[&candidates, &objects], &maps, &index);
    stats.polymorphic = polymorphic.iter().filter(|&&p| p).count() as u32;
    let takes_any = |tag: Tag| polymorphic.get(index(tag) as usize).copied().unwrap_or(false);
    let before = candidates.len();
    candidates.retain(|&(a, b)| !takes_any(a) && !takes_any(b));
    objects.retain(|&(a, b)| !takes_any(a) && !takes_any(b));
    stats.object_pairs = objects.len() as u32;
    stats.polymorphic_pairs = (before - candidates.len()) as u32;
    // (tag, tag, from a pointer field or one object): what one field points to, and what one
    // object is, need no field in common.
    let mut queue: VecDeque<(u32, u32, bool)> =
        candidates.iter().map(|&(a, b)| (index(a), index(b), false)).collect();
    queue.extend(objects.iter().map(|&(a, b)| (index(a), index(b), true)));
    let mut parent: Vec<u32> = (0..tags.len() as u32).collect();
    // Per component (at its root): its class tag, if it has one. Two classes are never one
    // structure (a derived class contains its base, CLASSES.md part 2); a component with a class
    // is named after it.
    let mut class: Vec<u32> = tags
        .iter()
        .enumerate()
        .map(|(i, t)| if t.class_id().is_some() { i as u32 } else { NO_TAG })
        .collect();
    // The groups: tags that one object connects directly, a subset of the merges (see
    // `direct`).
    let mut group: Vec<u32> = (0..tags.len() as u32).collect();
    let join = |group: &mut Vec<u32>, a: u32, b: u32| {
        let (ga, gb) = (super::infer::find(group, a), super::infer::find(group, b));
        if ga != gb {
            group[ga.max(gb) as usize] = ga.min(gb);
        }
    };
    let mut round = 0;
    loop {
        let merged = stats.merged;
        while let Some((a, b, field)) = queue.pop_front() {
            if a == NO_TAG || b == NO_TAG {
                continue;
            }
            let (ra, rb) = (super::infer::find(&mut parent, a), super::infer::find(&mut parent, b));
            let direct = direct(tags[a as usize], tags[b as usize]);
            if ra == rb {
                if direct {
                    join(&mut group, a, b);
                }
                continue;
            }
            // Into the larger map; ties by index, so the result does not depend on the platform.
            let (big, small) = match maps[ra as usize].len().cmp(&maps[rb as usize].len()) {
                core::cmp::Ordering::Greater => (ra, rb),
                core::cmp::Ordering::Less => (rb, ra),
                core::cmp::Ordering::Equal if ra < rb => (ra, rb),
                core::cmp::Ordering::Equal => (rb, ra),
            };
            let (cb, cs) = (class[big as usize], class[small as usize]);
            if cb != NO_TAG && cs != NO_TAG {
                stats.refused_classes += 1;
                continue;
            }
            // A structure reaching beyond a class's layout is not the class's.
            let beyond = |class: u32, other: u32| {
                class != NO_TAG && {
                    let end = class_end[class as usize];
                    let from = u32::try_from(end.saturating_sub(15)).unwrap_or(u32::MAX);
                    !maps[other as usize].scan_from(from, |f| f.end() <= end)
                }
            };
            if beyond(cb, small) || beyond(cs, big) {
                stats.refused += 1;
                continue;
            }
            if !compatible(&maps[big as usize], &maps[small as usize])
                || !(field || common(&maps[big as usize], &maps[small as usize]))
            {
                stats.refused += 1;
                continue;
            }
            stats.merged += 1;
            if direct {
                join(&mut group, a, b);
            }
            let moved = core::mem::take(&mut maps[small as usize]);
            let target = &mut maps[big as usize];
            moved.for_each(|f| {
                // Pointer fields at the same place point to one structure.
                if let Some((x, y)) = target.absorb(f) {
                    queue.push_back((x, y, true));
                }
            });
            parent[small as usize] = big;
            least[big as usize] = least[big as usize].min(least[small as usize]);
            class[big as usize] = cb.min(cs);
        }
        // Two callees that receive one member object (the object at one offset of one
        // structure, as the merges so far have it).
        round += 1;
        if round > MEMBER_ROUNDS || (round > 1 && stats.merged == merged) {
            break;
        }
        // (the structure the object is in, its offset, the callee's tag.)
        let mut members: Vec<(u32, u32, u32)> = passes
            .iter()
            .filter_map(|p| match p.key {
                Key::Member(tag, offset) if !p.tag.is_none() && !takes_any(p.tag) && !takes_any(tag) => {
                    let (owner, callee) = (index(tag), index(p.tag));
                    (owner != NO_TAG && callee != NO_TAG)
                        .then(|| (super::infer::find(&mut parent, owner), offset, callee))
                }
                _ => None,
            })
            .collect();
        members.sort_unstable();
        members.dedup();
        for group in members.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            for other in &group[1..] {
                queue.push_back((group[0].2, other.2, true));
                stats.object_pairs += u32::from(round == 1);
            }
        }
        if queue.is_empty() {
            break;
        }
    }
    for (root, &c) in class.iter().enumerate() {
        if c != NO_TAG && super::infer::find(&mut parent, root as u32) == root as u32 {
            least[root] = c;
        }
    }

    // Components, named by their smallest tag, in tag order.
    let roots: Vec<u32> = (0..tags.len() as u32).map(|i| super::infer::find(&mut parent, i)).collect();
    let mut named: Vec<(u32, u32)> =
        (0..tags.len() as u32).filter(|&i| roots[i as usize] == i).map(|r| (least[r as usize], r)).collect();
    named.par_sort_unstable();
    let mut struct_of = vec![u32::MAX; tags.len()];
    let mut table = TypeTable::default();
    for &(name, root) in &named {
        struct_of[root as usize] = table.structs.len() as u32;
        table.structs.push(MergedStruct { tag: tags[name as usize], aliases: (0, 0), fields: (0, 0) });
    }
    let groups: Vec<u32> = (0..tags.len() as u32).map(|i| super::infer::find(&mut group, i)).collect();
    table.groups = groups
        .iter()
        .enumerate()
        .filter(|&(i, &g)| g != i as u32)
        .map(|(i, &g)| (tags[i], tags[g as usize]))
        .collect();
    table.by_callers = by_callers(&passes, &index, &roots, &groups, &polymorphic)
        .into_iter()
        .map(|(va, g)| (va, tags[g as usize]))
        .collect();
    let mut members: Vec<(u32, u32)> =
        roots.iter().enumerate().map(|(i, &r)| (struct_of[r as usize], i as u32)).collect();
    members.par_sort_unstable();
    let mut m = 0;
    for (s, &(_, root)) in named.iter().enumerate() {
        let start = table.aliases.len() as u32;
        while m < members.len() && members[m].0 as usize == s {
            let tag = tags[members[m].1 as usize];
            if tag != table.structs[s].tag {
                table.aliases.push(tag);
            }
            m += 1;
        }
        table.structs[s].aliases = (start, table.aliases.len() as u32 - start);
        let f0 = table.fields.len() as u32;
        let mut fields = Vec::new();
        core::mem::take(&mut maps[root as usize]).for_each(|f| fields.push(f));
        for f in &fields {
            let pointee = (f.pointee != NO_TAG).then(|| struct_of[roots[f.pointee as usize] as usize]);
            table.fields.push(MergedField {
                offset: f.offset,
                bits: f.bits,
                kind: f.kind,
                float: f.float,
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

/// The structures that take unrelated ones: per tag, whether its candidate partners (in tag
/// order) conflict with it, or with the partners before them, [`POLYMORPHIC_CONFLICTS`] times.
/// Classes and library records are left out (a class has its own rule: its extent).
fn polymorphic(
    candidates: &[&[(Tag, Tag)]],
    maps: &[Fields],
    index: &(impl Fn(Tag) -> u32 + Sync),
) -> Vec<bool> {
    let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(candidates.iter().map(|c| c.len() * 2).sum());
    for &(a, b) in candidates.iter().copied().flatten() {
        let (ia, ib) = (index(a), index(b));
        if ia == NO_TAG || ib == NO_TAG || ia == ib {
            continue;
        }
        if a.is_local() {
            pairs.push((ia, ib));
        }
        if b.is_local() {
            pairs.push((ib, ia));
        }
    }
    pairs.par_sort_unstable();
    pairs.dedup();
    let mut out = vec![false; maps.len()];
    for group in pairs.chunk_by(|x, y| x.0 == y.0) {
        if group.len() <= POLYMORPHIC_CONFLICTS as usize {
            continue;
        }
        let Some(mut all) = maps.get(group[0].0 as usize).cloned() else { continue };
        let mut conflicts = 0;
        for &(_, partner) in group {
            let Some(other) = maps.get(partner as usize) else { continue };
            if compatible(&all, other) {
                other.scan_from(0, |f| {
                    all.absorb(*f);
                    true
                });
            } else {
                conflicts += 1;
                if conflicts >= POLYMORPHIC_CONFLICTS {
                    out[group[0].0 as usize] = true;
                    break;
                }
            }
        }
    }
    out
}

/// The functions whose first parameter has no structure of its own, with the one structure
/// (an index into the table's structures) of the objects their callers pass there: what a
/// pointer with a structure points to, or an object (of a frame, a global, a member object)
/// that the callees with a structure there all give one structure. A function that receives
/// objects of two structures is in none.
fn by_callers(
    passes: &[Pass],
    index: &impl Fn(Tag) -> u32,
    roots: &[u32],
    groups: &[u32],
    polymorphic: &[bool],
) -> Vec<(Va, u32)> {
    let of = |tag: Tag, list: &[u32]| {
        let i = index(tag) as usize;
        (i < list.len() && !polymorphic[i]).then(|| list[i])
    };
    let root_of = |tag: Tag| of(tag, groups);
    // (callee, the structure of an object it receives).
    let mut evidence: Vec<(Va, u32)> = Vec::new();
    // (the object: kind, two numbers; the callee's structure or none; the callee).
    let mut objects: Vec<((u8, u64, u64), u32, Va)> = Vec::new();
    for p in passes {
        let typed = if p.tag.is_none() { Some(NO_TAG) } else { root_of(p.tag) };
        let Some(typed) = typed else { continue };
        let object = match p.key {
            Key::Frame(record, offset) => (0, u64::from(record), offset as u32 as u64),
            Key::Global(va) => (1, va.0, 0),
            Key::Member(tag, offset) => match of(tag, roots) {
                Some(root) => (2, u64::from(root), u64::from(offset)),
                None => continue,
            },
            Key::Struct(tag) => {
                if let (true, Some(root)) = (p.tag.is_none(), root_of(tag)) {
                    evidence.push((p.callee, root));
                }
                continue;
            }
        };
        objects.push((object, typed, p.callee));
    }
    objects.sort_unstable();
    objects.dedup();
    for group in objects.chunk_by(|a, b| a.0 == b.0) {
        // Sorted: the callees with a structure first.
        let first = group[0].1;
        if first == NO_TAG || group.iter().any(|g| g.1 != NO_TAG && g.1 != first) {
            continue;
        }
        evidence.extend(group.iter().filter(|g| g.1 == NO_TAG).map(|g| (g.2, first)));
    }
    evidence.sort_unstable();
    evidence.dedup();
    evidence.chunk_by(|a, b| a.0 == b.0).filter(|group| group.len() == 1).map(|group| group[0]).collect()
}

/// A merged pair that names one object type by direct evidence: both tags are structures of
/// parameters (an object passed on from parameter to parameter, two callees receiving one
/// object). A structure of a local value (loaded from memory, a call's result, a join of
/// several values) holds whatever the function's value classes put together: its merges make
/// layouts, not groups.
fn direct(a: Tag, b: Tag) -> bool {
    let parameter = |t: Tag| t.is_local() && t.index() < Tag::RESULT_INDEX;
    parameter(a) && parameter(b)
}

/// Sorts a field list and merges the entries of one place.
fn normalize(list: &mut Vec<CompField>) {
    list.sort_unstable_by_key(|f| (f.offset, f.bits, f.pointee));
    let mut out = 0;
    for i in 0..list.len() {
        let f = list[i];
        if out > 0 && list[out - 1].offset == f.offset && list[out - 1].bits == f.bits {
            combine(&mut list[out - 1], &f);
        } else {
            list[out] = f;
            out += 1;
        }
    }
    list.truncate(out);
}

/// Two descriptions of one field: kinds that disagree become unknown, the first pointee and
/// name are kept.
fn combine(g: &mut CompField, f: &CompField) {
    if g.kind == Kind::Unknown {
        g.kind = f.kind;
    } else if f.kind != Kind::Unknown && f.kind != g.kind {
        g.kind = Kind::Unknown;
    }
    if g.pointee == NO_TAG {
        g.pointee = f.pointee;
    }
    g.float |= f.float;
    g.name = g.name.or(f.name);
}

/// The fields of one component during the merge: a sorted list while small, an ordered map
/// once large (most components have a few fields; a map per component would cost a node each).
#[derive(Clone)]
enum Fields {
    List(Vec<CompField>),
    Map(BTreeMap<(u32, u16), CompField>),
}

/// Fields beyond which a component's list becomes a map.
const LIST_MAX: usize = 32;

impl Default for Fields {
    fn default() -> Self {
        Fields::List(Vec::new())
    }
}

impl Fields {
    fn len(&self) -> usize {
        match self {
            Fields::List(l) => l.len(),
            Fields::Map(m) => m.len(),
        }
    }

    /// Visits the fields starting at or after `from` in order until `visit` returns false;
    /// returns false when it did.
    fn scan_from(&self, from: u32, mut visit: impl FnMut(&CompField) -> bool) -> bool {
        match self {
            Fields::List(l) => l[l.partition_point(|g| g.offset < from)..].iter().all(&mut visit),
            Fields::Map(m) => m.range((from, 0)..).all(|(_, g)| visit(g)),
        }
    }

    /// Adds a field; returns the pair of pointees to unify when the place already held a
    /// pointer field.
    fn absorb(&mut self, f: CompField) -> Option<(u32, u32)> {
        let key = (f.offset, f.bits);
        let existing = match self {
            Fields::List(l) => match l.binary_search_by_key(&key, |g| (g.offset, g.bits)) {
                Ok(i) => Some(&mut l[i]),
                Err(i) => {
                    l.insert(i, f);
                    None
                }
            },
            Fields::Map(m) => match m.get_mut(&key) {
                Some(g) => Some(g),
                None => {
                    m.insert(key, f);
                    None
                }
            },
        };
        let pair = existing.and_then(|g| {
            let pair = (f.pointee != NO_TAG && g.pointee != NO_TAG && g.pointee != f.pointee)
                .then_some((g.pointee, f.pointee));
            combine(g, &f);
            pair
        });
        if let Fields::List(l) = self
            && l.len() > LIST_MAX
        {
            let map = core::mem::take(l).into_iter().map(|g| ((g.offset, g.bits), g)).collect();
            *self = Fields::Map(map);
        }
        pair
    }

    /// Every field, in order.
    fn for_each(self, mut f: impl FnMut(CompField)) {
        match self {
            Fields::List(l) => l.into_iter().for_each(f),
            Fields::Map(m) => m.into_values().for_each(&mut f),
        }
    }
}

/// Two layouts can be one structure: every pair of overlapping fields is nested (one inside the
/// other), and fields at the same place agree in kind. `O(small · log big)`.
fn compatible(big: &Fields, small: &Fields) -> bool {
    small.scan_from(0, |f| {
        let mut ok = true;
        // A field is at most 16 bytes: one starting 16 bytes or more before `f` ends before it.
        big.scan_from(f.offset.saturating_sub(15), |g| {
            if u64::from(g.offset) >= f.end() {
                return false;
            }
            if g.end() > u64::from(f.offset) {
                let g_outer = g.offset <= f.offset && g.end() >= f.end();
                let f_outer = f.offset <= g.offset && f.end() >= g.end();
                let same = g.offset == f.offset && g.bits == f.bits;
                let kinds = g.kind != Kind::Unknown && f.kind != Kind::Unknown && g.kind != f.kind;
                // A narrower access inside an integer field is a part of it (a byte test of a
                // flags word); inside a pointer or a float it is another structure.
                let inside_scalar = |outer: &CompField| matches!(outer.kind, Kind::Ptr | Kind::Float);
                let bad_nesting = !same && ((g_outer && inside_scalar(g)) || (f_outer && inside_scalar(f)));
                if !(g_outer || f_outer) || (same && kinds) || bad_nesting {
                    ok = false;
                    return false;
                }
            }
            true
        });
        ok
    })
}

/// Positive evidence that two layouts are one structure: a field in common (same offset and
/// width), or one of them without fields (a value only passed on). Two compatible but disjoint
/// layouts are usually two structures that a polymorphic parameter connects.
fn common(big: &Fields, small: &Fields) -> bool {
    if big.len() == 0 || small.len() == 0 {
        return true;
    }
    !small.scan_from(0, |f| {
        let mut found = false;
        big.scan_from(f.offset, |g| {
            if g.offset != f.offset {
                return false;
            }
            found |= g.bits == f.bits;
            !found
        });
        !found
    })
}
