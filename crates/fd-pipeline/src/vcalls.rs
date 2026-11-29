//! Virtual call sites in the pipeline (CLASSES.md part 2): the index of a whole run, what each
//! site can reach by the class model, the counters, and the measurement of the argument lists
//! against the implementations' interfaces.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use fd_classes::{ClassId, ClassIndex, MethodKind};
use fd_core::Va;
use fd_data::{VcallIndex, VcallSite};

use crate::classtypes::ClassTypes;
use crate::session::Session;
use crate::worker::Summary;

/// The counters of a run's virtual calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VcallCounts {
    /// Sites recognised, with the receiver's class known, resolved to one target.
    pub sites: u64,
    pub with_class: u64,
    pub resolved: u64,
    /// Functions with at least one site.
    pub functions: u64,
    /// Sites with a class (and implementations with summaries): the printed argument
    /// registers are the union of the implementations' parameters / differ.
    pub args_agree: u64,
    pub args_differ: u64,
    /// Functions with a site whose printed arguments differ, reprocessed with the
    /// implementations' parameters (in the second pass), and their first-pass thread time.
    pub rerun_functions: u64,
    pub rerun_nanos: u64,
}

/// The primary-chain descendants of each class (the classes whose base at offset 0 it is).
pub(crate) struct Descendants {
    children: Vec<Vec<ClassId>>,
}

impl Descendants {
    pub(crate) fn new(classes: &ClassIndex, types: &ClassTypes) -> Descendants {
        let mut children = vec![Vec::new(); classes.classes().len()];
        for c in classes.ids() {
            if let Some(b) = types.primary_base(c) {
                children[b.index()].push(c);
            }
        }
        Descendants { children }
    }

    /// The functions a call through slot `slot` of the table at `offset` of an object of static
    /// class `class` can reach: that slot in the table at the same offset of every class whose
    /// primary chain contains `class` (each function once; a pure or null slot is left out).
    pub(crate) fn implementations(
        &self,
        classes: &ClassIndex,
        class: ClassId,
        offset: i64,
        slot: u32,
        out: &mut Vec<u64>,
    ) {
        out.clear();
        let mut stack = vec![class];
        let mut steps = 0usize;
        while let Some(c) = stack.pop() {
            steps += 1;
            if steps > classes.classes().len() {
                break;
            }
            if let Some(t) = classes.table(c, offset)
                && let Some(s) = classes.slots(t).get(slot as usize)
                && s.function != 0
                && s.kind != MethodKind::Pure
                && !out.contains(&s.function)
            {
                out.push(s.function);
            }
            stack.extend(self.children.get(c.index()).into_iter().flatten().copied());
        }
        out.sort_unstable();
    }
}

impl Session {
    /// The virtual call sites of the last run over every function (CLASSES.md part 2); built
    /// by such a run, else by a summary-only run (as [`data_index`](Self::data_index)).
    pub fn vcall_index(&self) -> &VcallIndex {
        if self.vcalls.get().is_none() {
            let _ = self.data_index();
        }
        self.vcalls.get_or_init(VcallIndex::default)
    }
}

/// Stores the index of the per-function lists, and its counters.
pub(crate) fn build_index(session: &Session, lists: &[OnceLock<Box<[VcallSite]>>]) -> VcallCounts {
    let lists: Vec<&[VcallSite]> = lists.iter().map(|cell| cell.get().map_or(&[][..], |b| &b[..])).collect();
    let index = VcallIndex::build(&lists);
    let mut counts = VcallCounts {
        functions: lists.iter().filter(|l| !l.is_empty()).count() as u64,
        ..Default::default()
    };
    for s in index.sites() {
        counts.sites += 1;
        counts.with_class += u64::from(s.class().is_some());
        counts.resolved += u64::from(s.resolved != 0);
    }
    let _ = session.vcalls.set(index);
    counts
}

/// The virtual slots of the program, each with its implementations and its call sites' uses of
/// the result (`demand::SlotFamily`; INTERFACE.md section 5, "One answer per virtual slot"). A
/// slot belongs to the class that introduces it: the last class up the primary chain whose table
/// at the same offset has it. A function folded into the tables of several slots is a member of
/// each. Only the sites whose receiver's class the first pass knows are attached (the class flow
/// runs after return demand).
pub(crate) fn slot_families(
    session: &Session,
    records: &[Option<&crate::demand::DemandRecord>],
) -> Vec<crate::demand::SlotFamily> {
    use fd_discover::FuncId;
    let classes = session.class_index();
    let types = session.class_types();
    let descendants = Descendants::new(classes, types);
    let program = session.program();
    let has = |c: ClassId, offset: i64, slot: u32| {
        classes.table(c, offset).is_some_and(|t| classes.slots(t).len() > slot as usize)
    };
    let root = |class: u32, offset: i64, slot: u32| {
        let mut at = ClassId(class);
        for _ in 0..64 {
            match types.primary_base(at) {
                Some(base) if has(base, offset, slot) => at = base,
                _ => break,
            }
        }
        at
    };
    let mut ids: rustc_hash::FxHashMap<(u32, i64, u32), usize> = Default::default();
    let mut families: Vec<crate::demand::SlotFamily> = Vec::new();
    let mut found = Vec::new();
    // In class order, so that the families' order does not depend on the hash map.
    for c in classes.ids() {
        for t in classes.tables(c) {
            for slot in 0..classes.slots(t).len() as u32 {
                let key = (root(c.0, t.offset, slot).0, t.offset, slot);
                if ids.contains_key(&key) {
                    continue;
                }
                descendants.implementations(classes, ClassId(key.0), key.1, key.2, &mut found);
                let members = found.iter().filter_map(|&f| program.function_at(Va(f))).collect();
                ids.insert(key, families.len());
                families.push(crate::demand::SlotFamily { members, uses: Vec::new() });
            }
        }
    }
    let Some(index) = session.vcalls.get() else { return families };
    for s in index.sites() {
        let Some(class) = s.class() else { continue };
        let Some(record) = records.get(s.function as usize).copied().flatten() else { continue };
        let Ok(at) = record.vcall_uses.binary_search_by_key(&s.site, |u| u.0) else { continue };
        let key = (root(class, s.offset, s.slot).0, s.offset, s.slot);
        if let Some(&family) = ids.get(&key) {
            families[family].uses.push((FuncId::from_u32(s.function), record.vcall_uses[at].1));
        }
    }
    families
}

/// Compares each site's printed argument registers with the union of its implementations'
/// parameters (their summaries, all known after the bottom-up pass), counts what reprocessing
/// the functions that differ costs, and lists those sites (function, site, the union) in `out`.
pub(crate) fn measure_arguments(
    session: &Session,
    summaries: &[OnceLock<Summary>],
    durations: &[AtomicU64],
    counts: &mut VcallCounts,
    out: &mut Vec<(u32, u64, u16)>,
) {
    let Some(index) = session.vcalls.get() else { return };
    let classes = session.class_index();
    let types = session.class_types();
    let descendants = Descendants::new(classes, types);
    let program = session.program();
    let mut memo: rustc_hash::FxHashMap<(u32, i64, u32), Option<u16>> = Default::default();
    let mut found = Vec::new();
    let mut last_rerun = u32::MAX;
    for s in index.sites() {
        let Some(class) = s.class() else { continue };
        let join = *memo.entry((class, s.offset, s.slot)).or_insert_with(|| {
            descendants.implementations(classes, ClassId(class), s.offset, s.slot, &mut found);
            // The receiver, and every parameter some implementation has.
            let mut join = 1u16;
            for &f in &found {
                let summary = program.function_at(Va(f)).and_then(|id| summaries.get(id.index())?.get())?;
                join |= summary.params.present;
            }
            // Win64: a position holds one argument. Where the implementations disagree on its
            // register (one reads `rcx`, another only `xmm0`), the integer one stands for the
            // position: the receiver is a pointer, and the call site prints the vector
            // register where that is the one it sets.
            let abi = session.abi();
            if abi.args_share_positions {
                let ints = abi.int_args.len().min(8);
                for p in 0..ints.min(16 - ints) {
                    if join & (1 << p) != 0 {
                        join &= !(1 << (ints + p));
                    }
                }
            }
            (!found.is_empty()).then_some(join)
        });
        let Some(join) = join else { continue };
        if s.args == join {
            counts.args_agree += 1;
            continue;
        }
        counts.args_differ += 1;
        if last_rerun != s.function {
            last_rerun = s.function;
            counts.rerun_functions += 1;
            counts.rerun_nanos += durations.get(s.function as usize).map_or(0, |d| d.load(Ordering::Relaxed));
        }
        out.push((s.function, s.site, join));
    }
}

/// The name of a virtual slot as the cross references show it: `Control::vf35`
/// (`Multi::vf2_off40` for the table of a subobject at +40), the slot's member name after it.
pub(crate) fn slot_display(out: &mut String, classes: &ClassIndex, types: &ClassTypes, s: &VcallSite) {
    use std::fmt::Write;
    let Some(class) = s.class().and_then(|c| classes.get(ClassId(c))) else { return };
    let _ = write!(out, "{}::vf{}", class.name, s.slot);
    if s.offset != 0 {
        let _ = write!(out, "_off{}", s.offset);
    }
    let table = types.table_class(classes, ClassId(s.class), s.offset);
    if let Some(member) = table.and_then(|t| types.slot_name(t, s.slot))
        && member.len() > format!("vf{}", s.slot).len()
    {
        let _ = write!(out, " ({member})");
    }
}

/// The virtual call sites (indexes into the index's sites, by caller and address) that can
/// reach the function at `entry`, at most `limit`: for each slot it holds in class `D`'s table
/// at subobject `o`, the sites through that slot of `D` or a class of `D`'s primary chain at
/// `o`, and, for `o` other than 0, of the subobject's class and its primary chain at 0.
pub(crate) fn sites_reaching(session: &Session, entry: u64, limit: usize) -> Vec<usize> {
    let classes = session.class_index();
    let types = session.class_types();
    let Some(index) = session.vcalls.get() else { return Vec::new() };
    let mut keys: Vec<(u32, i64, u32)> = Vec::new();
    for role in classes.roles(entry) {
        let fd_classes::Role::Slot { class, table, slot } = role else { continue };
        let Some(t) = classes.tables(class).get(table as usize) else { continue };
        let chain = |start: ClassId, offset: i64, keys: &mut Vec<(u32, i64, u32)>| {
            let mut at = Some(start);
            for _ in 0..64 {
                let Some(c) = at else { break };
                keys.push((c.0, offset, slot));
                at = types.primary_base(c);
            }
        };
        chain(class, t.offset, &mut keys);
        if t.offset != 0
            && let Some(s) = crate::classtypes::subobject_class(classes, class, t.offset)
        {
            chain(s, 0, &mut keys);
        }
    }
    keys.sort_unstable();
    keys.dedup();
    let mut out: Vec<usize> = Vec::new();
    for (class, offset, slot) in keys {
        out.extend(index.slot_positions(class, offset, slot));
    }
    out.sort_unstable();
    out.dedup();
    out.truncate(limit);
    out
}

/// Virtual callers a method's header lists, at most.
const HEADER_CALLERS: usize = 8;

/// The header lines of a method's virtual callers (` * virtual caller (likely): f at 0x.., through
/// Control::vf35`), at most [`HEADER_CALLERS`] and then a count; empty when it has none.
pub(crate) fn caller_lines(session: &Session, entry: u64, out: &mut String) {
    use std::fmt::Write;
    out.clear();
    let sites = sites_reaching(session, entry, usize::MAX);
    let Some(index) = session.vcalls.get() else { return };
    let classes = session.class_index();
    let types = session.class_types();
    let program = session.program();
    for &i in sites.iter().take(HEADER_CALLERS) {
        let s = &index.sites()[i];
        out.push_str(" * virtual caller (likely): ");
        let caller = fd_discover::FuncId::from_u32(s.function);
        let mut name = String::new();
        crate::text::display_name(&mut name, session.names(), caller);
        crate::text::comment(out, &name);
        let _ = write!(out, " at {}, through ", Va(s.site));
        let mut slot = String::new();
        slot_display(&mut slot, classes, types, s);
        crate::text::comment(out, &slot);
        out.push('\n');
    }
    if sites.len() > HEADER_CALLERS {
        let _ = writeln!(out, " * virtual callers: {} more (xrefs --function)", sites.len() - HEADER_CALLERS);
    }
    let _ = program;
}
