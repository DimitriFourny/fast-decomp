//! Groups of functions by the structure of their first parameter (TYPES.md section 3b).
//!
//! A C++ class without a virtual table has no name in the image; what its member functions
//! share is the object they work on. After the whole-program structure merge, the functions
//! whose first parameter points to one merged structure are one group: the functions with a
//! structure of their own there, and those without one whose callers all pass objects of one
//! structure. Everything here is `likely` and changes no text but header lines and an index.

use std::fmt::Write;

use fd_analysis::types::unify::TypeTable;
use fd_analysis::types::{FIRST_RETURNED, FIRST_WRITE_ONLY, Tag};
use fd_discover::FuncId;

use crate::session::Session;

/// What a function of a group does with the structure, as far as its own code shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupRole {
    None,
    /// It stores to at least two fields of the structure, reads none of them and returns the
    /// object: it initialises the structure (a constructor, or an `init` function).
    ConstructorLike,
}

impl GroupRole {
    pub fn name(self) -> &'static str {
        match self {
            GroupRole::None => "-",
            GroupRole::ConstructorLike => "constructor-like",
        }
    }
}

/// One function of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupMember {
    pub func: FuncId,
    /// The group's name: the smallest of its tags (a name `types.h` declares, the merged
    /// structure's or an alias of it).
    pub group: Tag,
    /// The merged structure the group's tags are part of.
    pub structure: Tag,
    /// The functions of the group.
    pub count: u32,
    /// The function's own first parameter has no structure: its callers pass this one.
    pub by_callers: bool,
    pub role: GroupRole,
}

/// The groups of at least two functions, by structure (in the order of the merge's table),
/// then function.
#[derive(Clone, Debug, Default)]
pub struct StructGroups {
    pub members: Vec<GroupMember>,
    /// (function, its index in `members`), by function.
    by_function: Vec<(FuncId, u32)>,
}

/// What the grouping reads of a function: the tag of its first parameter's structure (its
/// published shape), its `Types::first_role`, and whether a class already has it (a method by
/// its role in the class model or by its callers' objects: the class is its group).
pub(crate) struct FunctionView<'a> {
    pub tag: &'a (dyn Fn(FuncId) -> Tag + Sync),
    pub role: &'a (dyn Fn(FuncId) -> u8 + Sync),
    pub in_class: &'a (dyn Fn(FuncId) -> bool + Sync),
}

pub(crate) fn groups(session: &Session, table: &TypeTable, view: &FunctionView<'_>) -> StructGroups {
    // Tag → structure of the table.
    let mut component: Vec<(Tag, u32)> = Vec::with_capacity(table.structs.len() + table.aliases.len());
    for (k, st) in table.structs.iter().enumerate() {
        if st.tag.class_id().is_some() {
            continue;
        }
        component.push((st.tag, k as u32));
        component.extend(table.struct_aliases(st).iter().map(|&alias| (alias, k as u32)));
    }
    component.sort_unstable();
    let structure = |tag: Tag| component.binary_search_by_key(&tag, |c| c.0).ok().map(|at| component[at].1);
    // A group is named by a structure the program's own code recovered: a class has its own
    // index, and a library record is typed by a prototype, not by what the functions share.
    let named = |tag: Tag| tag.is_local() && structure(tag).is_some();
    // (group, function, by its callers).
    let mut found: Vec<(Tag, FuncId, bool)> = Vec::new();
    let program = session.program();
    for function in program.functions() {
        let id = function.id();
        let tag = (view.tag)(id);
        if tag.is_local() && !(view.in_class)(id) {
            let group = table.group(tag);
            if named(group) {
                found.push((group, id, false));
            }
        }
    }
    for &(va, group) in &table.by_callers {
        let Some(id) = program.function_at(va) else { continue };
        if named(group) && (view.tag)(id).is_none() && !(view.in_class)(id) {
            found.push((group, id, true));
        }
    }
    found.sort_unstable();
    let mut members = Vec::new();
    for group in found.chunk_by(|a, b| a.0 == b.0) {
        if group.len() < 2 {
            continue;
        }
        let merged = structure(group[0].0).and_then(|k| table.structs.get(k as usize));
        members.extend(group.iter().map(|&(name, func, by_callers)| {
            let flags = if by_callers { 0 } else { (view.role)(func) };
            let built = flags & (FIRST_WRITE_ONLY | FIRST_RETURNED) == FIRST_WRITE_ONLY | FIRST_RETURNED;
            GroupMember {
                func,
                group: name,
                structure: merged.map_or(name, |st| st.tag),
                count: group.len() as u32,
                by_callers,
                role: if built { GroupRole::ConstructorLike } else { GroupRole::None },
            }
        }));
    }
    let mut by_function: Vec<(FuncId, u32)> =
        members.iter().enumerate().map(|(k, m): (usize, &GroupMember)| (m.func, k as u32)).collect();
    by_function.sort_unstable();
    StructGroups { members, by_function }
}

impl StructGroups {
    /// Groups, their functions, those grouped by their callers' objects, the constructor-like.
    pub fn counts(&self) -> [u32; 4] {
        let groups = self.members.chunk_by(|a, b| a.group == b.group).count();
        let by_callers = self.members.iter().filter(|m| m.by_callers).count();
        let built = self.members.iter().filter(|m| m.role == GroupRole::ConstructorLike).count();
        [groups as u32, self.members.len() as u32, by_callers as u32, built as u32]
    }

    /// The index in `members` of a function that is in a group.
    pub fn member_of(&self, func: FuncId) -> Option<usize> {
        let at = self.by_function.binary_search_by_key(&func, |m| m.0).ok()?;
        Some(self.by_function[at].1 as usize)
    }

    /// `struct s_<owner>_<index>` or the library record's name.
    fn structure_name(session: &Session, out: &mut String, tag: Tag) {
        let records = session.imports.records();
        let library = tag.record().and_then(|r| records.get(r)).map(|r| r.name);
        out.push_str("struct ");
        crate::facts::struct_name(out, tag, library);
    }

    /// The header line of member `k`:
    /// ` * structure group: struct s_1400_0 (likely: the first parameter of 17 functions; ...)`.
    pub(crate) fn header_line(&self, session: &Session, k: usize, out: &mut String) {
        let Some(m) = self.members.get(k) else { return };
        out.push_str(" * structure group: ");
        Self::structure_name(session, out, m.group);
        let _ = write!(out, " (likely: the first parameter of {} functions, structs.tsv", m.count);
        if m.by_callers {
            out.push_str("; of this one by the objects its callers pass");
        }
        if m.role == GroupRole::ConstructorLike {
            out.push_str("; constructor-like: it only stores to the structure and returns it");
        }
        out.push_str(")\n");
    }

    /// `structs.tsv`: one line per function of a group.
    pub fn index(&self, session: &Session) -> String {
        let mut out = String::from("group\tstructure\tfunctions\taddress\tname\tmember_by\trole\n");
        let (mut name, mut structure) = (String::new(), String::new());
        for m in &self.members {
            name.clear();
            Self::structure_name(session, &mut name, m.group);
            structure.clear();
            Self::structure_name(session, &mut structure, m.structure);
            let function = session.program().function(m.func);
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                name,
                structure,
                m.count,
                function.entry(),
                session.names().function(m.func),
                if m.by_callers { "callers" } else { "parameter" },
                m.role.name(),
            );
        }
        out
    }
}
