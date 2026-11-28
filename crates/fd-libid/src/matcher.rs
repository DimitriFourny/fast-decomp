//! Naming a program's functions from signature files (docs/internals/LIBID.md, section 5).
//!
//! The program's functions are grouped by signature (code hash, length, data context): a group of
//! several is look-alikes, of which the code cannot tell the library function. A group's
//! candidates are the entries of its signature. A function is **named** when its candidates
//! have one name and no program's own code looks the same, by its code alone (it calls nothing,
//! has no look-alike and enough bytes that are not masked), by its call context (the names of
//! the functions it calls, once known, agree with exactly one name's entries), or, for long
//! functions of the program's own library build, by its code although its calls cannot be
//! checked. Rounds repeat while new names make call contexts known. Anything else gets its
//! **candidates**, never a name (LIBID.md, section 6).

use fd_discover::{FuncId, Program};

use crate::file::{CALLS, Entry, OWN, SigFile};
use crate::hash::name_hash;
use crate::sig::ProgramSigs;

/// The decision rules (their values are measured: LIBID.md, section 6).
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    /// A function with fewer bytes than this that are not masked gets no name from its code
    /// alone.
    pub min_info: u32,
    /// The same for a function that refers to nothing (no import, data or other function): such
    /// short code is generic (`__ExceptionPtrSwap` is a `shared_ptr<Box>::swap` of a program).
    pub min_info_pure: u32,
    /// A function that calls others whose call context cannot be checked needs this many
    /// bytes that are not masked, and an entry of a file of the program's own library build or
    /// toolset (in others a function keeps its code while its callees change).
    pub min_info_unchecked: u32,
    /// Rounds of call contexts at most.
    pub max_rounds: u32,
    /// Template instances get a name from their code alone (without call context).
    pub templates_by_code: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            min_info: 16,
            min_info_pure: 48,
            min_info_unchecked: 64,
            max_rounds: 8,
            templates_by_code: false,
        }
    }
}

/// Why a function got a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// The code and data context of a function that calls no other function.
    Code,
    /// The call context too: the functions it calls have the names the entry says, known in
    /// round `n`.
    Calls(u8),
    /// The code and data context of a function that calls others, some of which have no name
    /// (so the call context could not be checked): only for long functions
    /// ([`Rules::min_info_unchecked`]).
    Unchecked,
}

/// A name a function got: entry `entry` of file `file`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Named {
    pub function: FuncId,
    pub file: u16,
    pub entry: u32,
    pub evidence: Evidence,
}

/// What the files say about the program's functions.
#[derive(Clone, Debug, Default)]
pub struct Matches {
    /// Named functions, by function id.
    pub named: Vec<Named>,
    /// Functions of at least `Rules::min_info` bytes not masked with several candidate names
    /// (or that look like a program's own code too): (function, index into `lists`), by
    /// function id.
    pub ambiguous: Vec<(FuncId, u32)>,
    /// Candidate lists, shared by look-alikes: the candidates' (file, name index), sorted by
    /// name, and whether a program's own code looks the same.
    pub lists: Vec<(Vec<(u16, u32)>, bool)>,
}

impl Matches {
    pub fn named(&self, id: FuncId) -> Option<&Named> {
        let at = self.named.binary_search_by_key(&id, |n| n.function).ok()?;
        self.named.get(at)
    }

    /// The candidates of an ambiguous function, and whether a program's own code looks the same.
    pub fn candidates(&self, id: FuncId) -> Option<(&[(u16, u32)], bool)> {
        let at = self.ambiguous.binary_search_by_key(&id, |a| a.0).ok()?;
        let (list, own) = self.lists.get(self.ambiguous.get(at)?.1 as usize)?;
        Some((list.as_slice(), *own))
    }
}

/// One candidate entry.
#[derive(Clone, Copy)]
struct Cand {
    file: u16,
    entry: u32,
    e: Entry,
}

/// The program's functions of one signature (code, length and data context) and the entries
/// that describe it.
struct Group {
    sig: crate::sig::Signature,
    members: Vec<u32>,
    cands: Vec<Cand>,
    /// The candidate whose name is the only one, none being own code.
    single: Option<Cand>,
}

/// Matches every function of `program` against `files`; `exact` says which of them are of the
/// program's own library build or toolset ([`Rules::min_info_unchecked`]). `twins` are the
/// files whose entries say which code several functions share (every file of the program's
/// family: the same code under two names in another toolset's file means the code does not
/// tell them apart). `known` gives the names functions already have (symbols, exports,
/// imports, debug information): they make call contexts known.
pub fn run<'k>(
    files: &[&SigFile],
    exact: &[bool],
    twins: &[&SigFile],
    program: &Program,
    sigs: &ProgramSigs,
    known: &(dyn Fn(FuncId) -> Option<&'k str> + Sync),
    rules: Rules,
) -> Matches {
    use rayon::prelude::*;
    let n = program.num_functions();
    let name_of = |c: &Cand| files[usize::from(c.file)].name(c.e.name);
    // The functions to match by signature; funclets are named after their parent (a
    // look-alike of another parent's) and import thunks after their import.
    let mut keyed: Vec<((u64, u32, u64), u32)> = (0..n)
        .into_par_iter()
        .filter_map(|i| {
            let f = program.function(FuncId::from_u32(i as u32));
            let sig = sigs.sigs.get(i)?;
            (sig.len > 0 && f.thunk_import().is_none() && f.funclet().is_none())
                .then_some(((sig.code, sig.len, sig.data), i as u32))
        })
        .collect();
    keyed.par_sort_unstable();
    // Groups of look-alikes, with their candidates (in parallel: a probe per file each).
    let mut bounds: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    for k in 1..=keyed.len() {
        if k == keyed.len() || keyed[k].0 != keyed[start].0 {
            bounds.push((start, k));
            start = k;
        }
    }
    let groups: Vec<Group> = bounds
        .par_iter()
        .filter_map(|&(lo, hi)| {
            let ((code, len, data), first) = keyed[lo];
            let mut cands = Vec::new();
            for (k, file) in files.iter().enumerate() {
                for j in file.lookup(code) {
                    let Some(e) = file.entry(j as u32) else { continue };
                    if e.len == len && e.data == data {
                        cands.push(Cand { file: k as u16, entry: j as u32, e: *e });
                    }
                }
            }
            if cands.is_empty() {
                return None;
            }
            let single = single_name(&cands, &name_of);
            let members = keyed[lo..hi].iter().map(|m| m.1).collect();
            Some(Group { sig: sigs.sigs[first as usize], members, cands, single })
        })
        .collect();
    // The name hash every function is known by (0: none yet).
    let mut names: Vec<u64> = (0..n)
        .map(|i| {
            let id = FuncId::from_u32(i as u32);
            if program.function(id).thunk_import().is_some() {
                return 0;
            }
            known(id).map_or(0, name_hash)
        })
        .collect();
    let info = |sig: &crate::sig::Signature| sig.len.saturating_sub(sig.masked);
    let calls = |g: &Group| !sigs.callees_of(FuncId::from_u32(g.members[0])).is_empty();
    let generic = |g: &Group, c: &Cand| {
        (!rules.templates_by_code && is_template_instance(name_of(c))) || has_twin(twins, &g.sig, name_of(c))
    };
    // Per function: its name so far.
    let mut decided: Vec<Option<Named>> = vec![None; n];
    // The code alone names a function that calls nothing and has no look-alike.
    for g in &groups {
        let min = if g.sig.refs == 0 { rules.min_info_pure } else { rules.min_info };
        if g.members.len() == 1
            && !calls(g)
            && info(&g.sig) >= min
            && let Some(c) = g.single
            && !generic(g, &c)
        {
            let function = FuncId::from_u32(g.members[0]);
            decided[function.index()] =
                Some(Named { function, file: c.file, entry: c.entry, evidence: Evidence::Code });
        }
    }
    let learn = |decided: &[Option<Named>], names: &mut Vec<u64>| {
        for d in decided.iter().flatten() {
            if names[d.function.index()] == 0 {
                let e = files[usize::from(d.file)].entry(d.entry).map_or(crate::file::NO_NAME, |e| e.name);
                names[d.function.index()] = name_hash(files[usize::from(d.file)].name(e));
            }
        }
    };
    learn(&decided, &mut names);
    // Then the call contexts, in rounds, as names become known; when no round names more, the
    // long functions whose call context cannot be checked, and rounds again.
    let mut round = 0u32;
    let mut unchecked_done = false;
    let mut hashes: Vec<u64> = Vec::new();
    let mut sorted: Vec<u64> = Vec::new();
    while round < rules.max_rounds {
        round += 1;
        let mut new = Vec::new();
        for g in groups.iter().filter(|g| calls(g)) {
            if g.members.iter().all(|&m| decided[m as usize].is_some()) {
                continue;
            }
            // Every member's call context must be known and differ from the others'.
            hashes.clear();
            hashes.extend(
                g.members.iter().map(|&m| calls_hash_of(sigs, FuncId::from_u32(m), &names).unwrap_or(0)),
            );
            if hashes.contains(&0) {
                continue;
            }
            sorted.clone_from(&hashes);
            sorted.sort_unstable();
            for (k, &m) in g.members.iter().enumerate() {
                let h = hashes[k];
                let alike = sorted.partition_point(|&x| x <= h) - sorted.partition_point(|&x| x < h);
                if decided[m as usize].is_some() || alike > 1 {
                    continue;
                }
                let mut agreeing = g.cands.iter().filter(|c| c.e.flags & CALLS != 0 && c.e.calls == h);
                let Some(first) = agreeing.next().copied() else { continue };
                let mut chosen = Some(first);
                for c in agreeing {
                    if c.e.flags & OWN != 0 || name_of(c) != name_of(&first) {
                        chosen = None;
                        break;
                    }
                }
                if let Some(c) = chosen.filter(|c| c.e.flags & OWN == 0) {
                    let function = FuncId::from_u32(m);
                    new.push(Named {
                        function,
                        file: c.file,
                        entry: c.entry,
                        evidence: Evidence::Calls(round as u8),
                    });
                }
            }
        }
        if new.is_empty() {
            if unchecked_done {
                break;
            }
            unchecked_done = true;
            for g in groups.iter().filter(|g| g.members.len() == 1 && calls(g)) {
                let m = g.members[0];
                if decided[m as usize].is_none()
                    && info(&g.sig) >= rules.min_info_unchecked
                    && calls_hash_of(sigs, FuncId::from_u32(m), &names).is_none()
                    && let Some(c) = g.single
                    && g.cands.iter().all(|c| exact.get(usize::from(c.file)).copied().unwrap_or(false))
                    && !generic(g, &c)
                {
                    let function = FuncId::from_u32(m);
                    new.push(Named { function, file: c.file, entry: c.entry, evidence: Evidence::Unchecked });
                }
            }
            if new.is_empty() {
                break;
            }
        }
        for named in new {
            decided[named.function.index()] = Some(named);
        }
        learn(&decided, &mut names);
    }
    let mut out = Matches { named: decided.iter().flatten().copied().collect(), ..Matches::default() };
    // The candidates of the others, a list per group; code that short says too little for a
    // list to help.
    for g in groups.iter().filter(|g| info(&g.sig) >= rules.min_info) {
        let undecided: Vec<u32> =
            g.members.iter().copied().filter(|&m| decided[m as usize].is_none()).collect();
        if undecided.is_empty() {
            continue;
        }
        let own = g.cands.iter().any(|c| c.e.flags & OWN != 0);
        let mut list: Vec<(u16, u32)> =
            g.cands.iter().filter(|c| c.e.flags & OWN == 0).map(|c| (c.file, c.e.name)).collect();
        list.sort_unstable();
        list.dedup();
        list.sort_by(|a, b| files[usize::from(a.0)].name(a.1).cmp(files[usize::from(b.0)].name(b.1)));
        list.dedup_by(|a, b| files[usize::from(a.0)].name(a.1) == files[usize::from(b.0)].name(b.1));
        if list.is_empty() {
            continue;
        }
        let index = out.lists.len() as u32;
        out.lists.push((list, own));
        out.ambiguous.extend(undecided.into_iter().map(|m| (FuncId::from_u32(m), index)));
    }
    out.ambiguous.sort_unstable_by_key(|a| a.0);
    out
}

/// Whether another function has the same code and length (with any data context) in some
/// file: a library function of another name (`_gmtime64` and `_localtime64`, which differ only
/// by what their callees are; two constructors that differ only by their vtable's contents) or
/// a program's own code.
fn has_twin(files: &[&SigFile], sig: &crate::sig::Signature, name: &str) -> bool {
    files.iter().any(|f| {
        f.lookup(sig.code)
            .filter_map(|j| f.entry(j as u32))
            .any(|e| e.len == sig.len && (e.flags & OWN != 0 || f.name(e.name) != name))
    })
}

/// A template instance: `?$` in a decorated name, `<` in an undecorated one. Instances of one
/// template over other arguments often compile to the same code (`basic_streambuf<char>`,
/// `<wchar_t>`, `<unsigned short>`), and a file holds the instances one program had.
pub fn is_template_instance(name: &str) -> bool {
    if name.starts_with('?') { name.contains("?$") } else { name.contains('<') }
}

/// The candidate whose name is the only one, when no candidate is a program's own code.
fn single_name<'n>(cands: &[Cand], name_of: &impl Fn(&Cand) -> &'n str) -> Option<Cand> {
    let first = *cands.first()?;
    if cands.iter().any(|c| c.e.flags & OWN != 0) {
        return None;
    }
    let name = name_of(&first);
    cands.iter().all(|c| name_of(c) == name).then_some(first)
}

/// The call context of `id` from the name hashes known so far (0: unknown); hashed as
/// `build::calls_hash` hashes the names.
fn calls_hash_of(sigs: &ProgramSigs, id: FuncId, names: &[u64]) -> Option<u64> {
    use crate::hash::Hasher;
    let mut h = Hasher::new(4);
    for &callee in sigs.callees_of(id) {
        let hash = *names.get(callee as usize)?;
        if hash == 0 {
            return None;
        }
        h.u64(hash);
    }
    Some(h.finish())
}
