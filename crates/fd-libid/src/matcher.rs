//! Naming a program's functions from signature files (docs/internals/LIBID.md, section 5).
//!
//! A function is looked up by its code hash; the entries of the same length and data context
//! are its candidates. It is **named** when the candidates have one name, no program's own code
//! looks the same, and either it is at least [`Rules::min_len`] bytes long or its call context
//! (the names of the functions it calls, once those are known) agrees with the entries. Rounds
//! repeat while new names make further call contexts known. A function whose candidates have
//! several names, or look like a program's own code, gets **candidates**, never a name.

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
        Rules { min_info: 16, min_info_pure: 48, min_info_unchecked: 64, max_rounds: 8, templates_by_code: false }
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
    /// (or that look like a program's own code too): (function, the candidates' (file, name
    /// index), sorted by name, whether own code looks the same), by function id.
    pub ambiguous: Vec<(FuncId, Vec<(u16, u32)>, bool)>,
}

impl Matches {
    pub fn named(&self, id: FuncId) -> Option<&Named> {
        let at = self.named.binary_search_by_key(&id, |n| n.function).ok()?;
        self.named.get(at)
    }

    /// The candidates of an ambiguous function, and whether a program's own code looks the same.
    pub fn candidates(&self, id: FuncId) -> Option<(&[(u16, u32)], bool)> {
        let at = self.ambiguous.binary_search_by_key(&id, |a| a.0).ok()?;
        self.ambiguous.get(at).map(|a| (a.1.as_slice(), a.2))
    }
}

/// One candidate entry.
#[derive(Clone, Copy)]
struct Cand {
    file: u16,
    entry: u32,
    e: Entry,
}

/// Matches every function of `program` against `files`; `exact` says which of them are of the
/// program's own library build or toolset ([`Rules::min_info_unchecked`]). `twins` are the files whose entries say
/// which code several functions share (every file of the program's family: the same code under
/// two names in another toolset's file means the code does not tell them apart). `known` gives
/// the names functions already have (symbols, exports, imports, debug information): they make
/// call contexts known.
pub fn run<'k>(
    files: &[&SigFile],
    exact: &[bool],
    twins: &[&SigFile],
    program: &Program,
    sigs: &ProgramSigs,
    known: &(dyn Fn(FuncId) -> Option<&'k str> + Sync),
    rules: Rules,
) -> Matches {
    let n = program.num_functions();
    // Candidates of every function that has some (in parallel: a probe per file each).
    let found: Vec<(u32, Vec<Cand>)> = {
        use rayon::prelude::*;
        (0..n)
            .into_par_iter()
            .filter_map(|i| {
                let f = program.function(FuncId::from_u32(i as u32));
                // Funclets are named after their parent: a look-alike of another parent's.
                if f.thunk_import().is_some() || f.funclet().is_some() {
                    return None;
                }
                let sig = sigs.sigs.get(i)?;
                if sig.len == 0 {
                    return None;
                }
                let mut cands = Vec::new();
                for (k, file) in files.iter().enumerate() {
                    for j in file.lookup(sig.code) {
                        let Some(e) = file.entry(j as u32) else { continue };
                        if e.len == sig.len && e.data == sig.data {
                            cands.push(Cand { file: k as u16, entry: j as u32, e: *e });
                        }
                    }
                }
                (!cands.is_empty()).then_some((i as u32, cands))
            })
            .collect()
    };
    // The name hash every function is known by (0: none yet).
    let mut names: Vec<u64> = (0..n)
        .map(|i| {
            let id = FuncId::from_u32(i as u32);
            let f = program.function(id);
            if f.thunk_import().is_some() {
                return 0;
            }
            known(id).map_or(0, name_hash)
        })
        .collect();
    let name_of = |c: &Cand| files[usize::from(c.file)].name(c.e.name);
    // Functions of the program that look alike (the same code, length and data context): at
    // most one of them is the library function the entries describe (a program has one
    // function of a name), so the code alone names none of them.
    let key = |k: usize| {
        let s = &sigs.sigs[found[k].0 as usize];
        (s.code, s.len, s.data)
    };
    let mut order: Vec<usize> = (0..found.len()).collect();
    order.sort_unstable_by_key(|&k| (key(k), k));
    let mut group = vec![0u32; found.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (pos, &k) in order.iter().enumerate() {
        if pos == 0 || key(order[pos - 1]) != key(k) {
            groups.push(Vec::new());
        }
        group[k] = (groups.len() - 1) as u32;
        if let Some(g) = groups.last_mut() {
            g.push(k);
        }
    }
    // Per candidate function: its decision so far.
    let mut decided: Vec<Option<Named>> = vec![None; found.len()];
    let info = |i: u32| sigs.sigs[i as usize].len.saturating_sub(sigs.sigs[i as usize].masked);
    // The code alone names a function that calls nothing.
    for (k, (i, cands)) in found.iter().enumerate() {
        let id = FuncId::from_u32(*i);
        let sig = &sigs.sigs[*i as usize];
        let min = if sig.refs == 0 { rules.min_info_pure } else { rules.min_info };
        if groups[group[k] as usize].len() == 1
            && sigs.callees_of(id).is_empty()
            && info(*i) >= min
            && let Some(c) = single_name(cands, &name_of)
            && (rules.templates_by_code || !is_template_instance(name_of(&c)))
            && !has_twin(twins, sig, name_of(&c))
        {
            decided[k] = Some(Named { function: id, file: c.file, entry: c.entry, evidence: Evidence::Code });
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
    while round < rules.max_rounds {
        round += 1;
        let mut new = Vec::new();
        // The call context of every candidate function with callees (0: not known yet).
        let hashes: Vec<u64> = found
            .iter()
            .map(|(i, _)| {
                let id = FuncId::from_u32(*i);
                if sigs.callees_of(id).is_empty() { 0 } else { calls_hash_of(sigs, id, &names).unwrap_or(0) }
            })
            .collect();
        // Per group of look-alikes: how many have each call context, how many none known.
        let mut per_hash: rustc_hash::FxHashMap<(u32, u64), u32> = rustc_hash::FxHashMap::default();
        let mut unknown = vec![0u32; groups.len()];
        for (k, &h) in hashes.iter().enumerate() {
            if groups[group[k] as usize].len() > 1 {
                if h == 0 {
                    unknown[group[k] as usize] += 1;
                } else {
                    *per_hash.entry((group[k], h)).or_default() += 1;
                }
            }
        }
        for (k, (i, cands)) in found.iter().enumerate() {
            let h = hashes[k];
            if decided[k].is_some() || h == 0 {
                continue;
            }
            let id = FuncId::from_u32(*i);
            // Its look-alikes must call other functions, all known.
            if groups[group[k] as usize].len() > 1
                && (unknown[group[k] as usize] > 0 || per_hash.get(&(group[k], h)).copied() != Some(1))
            {
                continue;
            }
            let agreeing: Vec<Cand> =
                cands.iter().filter(|c| c.e.flags & CALLS != 0 && c.e.calls == h).copied().collect();
            if let Some(c) = single_name(&agreeing, &name_of) {
                new.push((k, Named { function: id, file: c.file, entry: c.entry, evidence: Evidence::Calls(round as u8) }));
            }
        }
        if new.is_empty() {
            if unchecked_done {
                break;
            }
            unchecked_done = true;
            for (k, (i, cands)) in found.iter().enumerate() {
                let id = FuncId::from_u32(*i);
                if decided[k].is_none()
                    && groups[group[k] as usize].len() == 1
                    && info(*i) >= rules.min_info_unchecked
                    && calls_hash_of(sigs, id, &names).is_none()
                    && let Some(c) = single_name(cands, &name_of)
                    && cands.iter().all(|c| exact.get(usize::from(c.file)).copied().unwrap_or(false))
                    && (rules.templates_by_code || !is_template_instance(name_of(&c)))
                    && !has_twin(twins, &sigs.sigs[*i as usize], name_of(&c))
                {
                    new.push((k, Named { function: id, file: c.file, entry: c.entry, evidence: Evidence::Unchecked }));
                }
            }
            if new.is_empty() {
                break;
            }
        }
        for (k, named) in new {
            decided[k] = Some(named);
        }
        learn(&decided, &mut names);
    }
    let mut out = Matches::default();
    for (k, (i, cands)) in found.iter().enumerate() {
        match decided[k] {
            Some(named) => out.named.push(named),
            // Code that short says too little for a list to help.
            None if info(*i) >= rules.min_info => {
                let own = cands.iter().any(|c| c.e.flags & OWN != 0);
                let mut list: Vec<(u16, u32)> =
                    cands.iter().filter(|c| c.e.flags & OWN == 0).map(|c| (c.file, c.e.name)).collect();
                list.sort_unstable();
                list.dedup();
                list.sort_by(|a, b| files[usize::from(a.0)].name(a.1).cmp(files[usize::from(b.0)].name(b.1)));
                list.dedup_by(|a, b| files[usize::from(a.0)].name(a.1) == files[usize::from(b.0)].name(b.1));
                if !list.is_empty() {
                    out.ambiguous.push((FuncId::from_u32(*i), list, own));
                }
            }
            None => {}
        }
    }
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
