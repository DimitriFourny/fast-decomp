//! From reporter calls to facts about the functions that make them: the source files and
//! lines they name, and the function name, when the rules can tell it.
//!
//! The function-name argument names the function *whose source text holds the reporting
//! macro*: after inlining, a function's calls also carry the names of the functions inlined
//! into it. A source function is identified by its file, its name as written
//! (`scene/gui/control.cpp` + `get_minimum_size`; a `__PRETTY_FUNCTION__` text tells
//! overloads apart) and its lines (two `"resize"` of one file in disjoint line ranges are two
//! functions); its **users** are the functions whose calls carry it. Names of functions in
//! headers and lambdas name nothing: such code is inline (a header's function is inlined where
//! it is used, a lambda into the function that defines it), so a function whose calls carry
//! one is more often the function it was inlined into than that function itself (measured:
//! `docs/internals/NAMES.md`). A function is named:
//!
//! - [`Rule::Unique`]: its calls carry one name, and no other function's do;
//! - [`Rule::UniqueAmong`]: they carry several, and exactly one of them no other function's
//!   calls carry (the others are inlined helpers);
//!
//! Otherwise the function gets no name; its header lists the candidates. (Two more rules were
//! measured and dropped for their precision, `docs/internals/NAMES.md`: the last name in file order among
//! several unique ones, and the one copy that carries a shared name alone.)

use fd_discover::FuncId;
use rustc_hash::FxHashMap;

use super::roles::{Reporter, Texts, line_of, path_of};
use super::scan::{Callee, Site};
use super::text::source_path;

/// Why a function got its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Rule {
    Unique,
    UniqueAmong,
}

impl Rule {
    pub const ALL: [Rule; 2] = [Rule::Unique, Rule::UniqueAmong];

    pub fn name(self) -> &'static str {
        match self {
            Rule::Unique => "unique",
            Rule::UniqueAmong => "unique-among",
        }
    }
}

/// The lines of one file that a function's calls name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLines {
    /// The path (text id), without `./` and line suffix.
    pub file: u32,
    /// Smallest and largest line; 0 when the calls name none.
    pub first: u32,
    pub last: u32,
    pub sites: u32,
    pub implementation: bool,
}

/// One function name a function's calls carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameEvidence {
    /// The string as written (text id).
    pub text: u32,
    /// The file of the calls that carry it (text id).
    pub file: u32,
    pub first: u32,
    pub last: u32,
    pub sites: u32,
    /// The functions whose calls carry it (this one included).
    pub users: u32,
    /// The file is an implementation file (`.c`, `.cpp`), not a header.
    pub implementation: bool,
}

/// What the reporter calls say about one function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionFacts {
    pub function: FuncId,
    pub files: Vec<FileLines>,
    /// By text order of (file, text).
    pub names: Vec<NameEvidence>,
    /// The name it gets: an index into `names`, and the rule.
    pub chosen: Option<(usize, Rule)>,
    /// Its reporter calls.
    pub sites: u32,
}

impl FunctionFacts {
    pub fn name(&self) -> Option<&NameEvidence> {
        self.names.get(self.chosen?.0)
    }

    pub fn rule(&self) -> Option<Rule> {
        self.chosen.map(|c| c.1)
    }
}

/// One reporter call, reduced to what it says.
struct Said {
    function: FuncId,
    file: u32,
    implementation: bool,
    line: u32,
    name: Option<u32>,
}

/// The facts of every function with a reporter call, by function; `sites` sorted by callee.
/// `min_sites`: the calls a [`Rule::Unique`] name needs ([`super::Input::unique_min_calls`]).
pub(crate) fn facts(
    reporters: &[Reporter],
    sites: &[Site],
    texts: &mut Texts<'_>,
    min_sites: u32,
) -> Vec<FunctionFacts> {
    let by_callee: FxHashMap<Callee, &Reporter> = reporters.iter().map(|r| (r.callee, r)).collect();
    let mut said: Vec<Said> = Vec::new();
    for site in sites {
        let Some(r) = by_callee.get(&site.callee) else { continue };
        let Some(path_id) = path_of(site.args[r.file], texts) else { continue };
        let Some(path) = source_path(texts.get(path_id)) else { continue };
        let (path, implementation, own_line) = (path.path.to_string(), path.implementation, path.line);
        let line = r.line.and_then(|k| line_of(site.args[k])).or(own_line).unwrap_or(0);
        let name = r.function.and_then(|k| texts.text(site.args[k])).filter(|&id| texts.is_function(id));
        let file = texts.intern(&path);
        said.push(Said { function: site.function, file, implementation, line, name });
    }
    said.sort_unstable_by_key(|s| (s.function, s.file, s.name, s.line));
    let mut out: Vec<FunctionFacts> = Vec::new();
    let mut start = 0;
    while start < said.len() {
        let function = said[start].function;
        let end = start + said[start..].partition_point(|s| s.function == function);
        out.push(function_facts(function, &said[start..end]));
        start = end;
    }
    count_users(&mut out);
    for f in &mut out {
        f.chosen = choose(&f.names, min_sites, |n| n.implementation && !is_lambda(texts.get(n.text)));
    }
    out
}

/// Whether a function name is a lambda's (`…::<lambda(int)>`, `{lambda()#1}`, `<lambda_1>`,
/// clang's `(anonymous class)::operator()` and `(lambda)::operator()`):
/// a lambda is inlined into the function that defines it so often that its name names
/// neither.
fn is_lambda(text: &str) -> bool {
    text.contains("<lambda")
        || text.contains("{lambda")
        || text.contains("(anonymous class)::operator()")
        || text.contains("(lambda)::operator()")
}

/// The users of every name: the functions whose calls carry the same text from the same file
/// in overlapping line ranges. Two functions of one name in one file (`Widget::resize` and
/// `Label::resize`, both `"resize"` to `__FUNCTION__`) are told apart by their lines; a copy
/// inlined elsewhere carries lines of the original. When some call of the name has no line,
/// all its functions are one group.
fn count_users(out: &mut [FunctionFacts]) {
    // (file, text) → (first, last, function index, name index).
    type Occurrence = (u32, u32, usize, usize);
    let mut groups: FxHashMap<(u32, u32), Vec<Occurrence>> = FxHashMap::default();
    for (i, f) in out.iter().enumerate() {
        for (k, n) in f.names.iter().enumerate() {
            groups.entry((n.file, n.text)).or_default().push((n.first, n.last, i, k));
        }
    }
    for members in groups.values_mut() {
        if members.iter().any(|m| m.0 == 0) {
            let users = members.len() as u32;
            for m in members.iter() {
                out[m.2].names[m.3].users = users;
            }
            continue;
        }
        members.sort_unstable();
        let mut start = 0;
        while start < members.len() {
            let mut end = start + 1;
            let mut hull = members[start].1;
            while end < members.len() && members[end].0 <= hull {
                hull = hull.max(members[end].1);
                end += 1;
            }
            let users = (end - start) as u32;
            for m in &members[start..end] {
                out[m.2].names[m.3].users = users;
            }
            start = end;
        }
    }
}

/// The name the rules give: [`Rule::Unique`] (from at least `min_sites` calls) or
/// [`Rule::UniqueAmong`] over the names `eligible` accepts.
fn choose(
    names: &[NameEvidence],
    min_sites: u32,
    eligible: impl Fn(&NameEvidence) -> bool,
) -> Option<(usize, Rule)> {
    let unique: Vec<usize> =
        (0..names.len()).filter(|&i| names[i].users == 1 && eligible(&names[i])).collect();
    match (names.len(), unique.as_slice()) {
        (1, [only]) if names[*only].sites >= min_sites => Some((*only, Rule::Unique)),
        (1, _) => None,
        (_, [only]) => Some((*only, Rule::UniqueAmong)),
        _ => None,
    }
}

fn widen(first: &mut u32, last: &mut u32, line: u32) {
    if line == 0 {
        return;
    }
    if *first == 0 || line < *first {
        *first = line;
    }
    *last = (*last).max(line);
}

fn function_facts(function: FuncId, said: &[Said]) -> FunctionFacts {
    let mut files: Vec<FileLines> = Vec::new();
    let mut names: Vec<NameEvidence> = Vec::new();
    for s in said {
        match files.last_mut() {
            Some(f) if f.file == s.file => {
                f.sites += 1;
                widen(&mut f.first, &mut f.last, s.line);
            }
            _ => files.push(FileLines {
                file: s.file,
                first: s.line,
                last: s.line,
                sites: 1,
                implementation: s.implementation,
            }),
        }
        let Some(name) = s.name else { continue };
        match names.last_mut() {
            Some(n) if n.file == s.file && n.text == name => {
                n.sites += 1;
                widen(&mut n.first, &mut n.last, s.line);
            }
            _ => names.push(NameEvidence {
                text: name,
                file: s.file,
                first: s.line,
                last: s.line,
                sites: 1,
                users: 1,
                implementation: s.implementation,
            }),
        }
    }
    // Implementation files first, then by the number of calls, then by text order.
    files.sort_by_key(|f| (!f.implementation, std::cmp::Reverse(f.sites), f.file));
    let sites = said.len() as u32;
    FunctionFacts { function, files, names, chosen: None, sites }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strnames::roles::tests::{site, strings, view};
    use crate::strnames::roles::{Role, Texts};
    use crate::strnames::scan::{Arg, MAX_ARGS};

    fn reporter() -> Reporter {
        let mut roles = [Role::Other; MAX_ARGS];
        roles[0] = Role::Function;
        roles[1] = Role::File;
        roles[2] = Role::Line;
        Reporter {
            callee: Callee::Function(FuncId::from_u32(99)),
            calls: 0,
            sites: 0,
            callers: 0,
            file: 1,
            line: Some(2),
            function: Some(0),
            roles,
            stats: Default::default(),
        }
    }

    /// The name each function gets, by function number.
    fn named(texts: &Texts<'_>, facts: &[FunctionFacts]) -> Vec<(u32, Option<String>, Option<Rule>)> {
        facts
            .iter()
            .map(|f| (f.function.as_u32(), f.name().map(|n| texts.get(n.text).to_string()), f.rule()))
            .collect()
    }

    #[test]
    fn unique_names_inlined_helpers_and_lines() {
        let (bytes, at) = strings(&[
            "w.cpp",
            "own_a",
            "own_b",
            "helper",
            "resize",
            "util.h",
            "inline_fn",
            "f::<lambda(int)>",
            "lonely",
        ]);
        let view = view(&bytes);
        let mut texts = Texts::new(&view, &[]);
        let call = |function: u32, va: u64, name: usize, file: usize, line: i64| {
            site(function, va, &[Arg::Addr(at[name]), Arg::Addr(at[file]), Arg::Int(line)])
        };
        let sites = vec![
            // 0: its own name and a helper inlined into 0, 1 and 2.
            call(0, 0x10, 1, 0, 10),
            call(0, 0x11, 3, 0, 5),
            // 1: the same.
            call(1, 0x20, 2, 0, 20),
            call(1, 0x21, 3, 0, 5),
            // 2: only the helper: no name.
            call(2, 0x30, 3, 0, 5),
            // 3 and 4: one name in one file, disjoint lines: two functions.
            call(3, 0x40, 4, 0, 100),
            call(3, 0x41, 4, 0, 102),
            call(4, 0x50, 4, 0, 300),
            // 5: a header's name only; 6: a lambda's; neither names.
            call(5, 0x60, 6, 5, 7),
            call(6, 0x70, 7, 0, 50),
            // 7: one unique name, with a call that has no line.
            call(7, 0x80, 8, 0, 0),
        ];
        let out = facts(&[reporter()], &sites, &mut texts, 1);
        assert_eq!(
            named(&texts, &out),
            [
                (0, Some("own_a".into()), Some(Rule::UniqueAmong)),
                (1, Some("own_b".into()), Some(Rule::UniqueAmong)),
                (2, None, None),
                (3, Some("resize".into()), Some(Rule::Unique)),
                (4, Some("resize".into()), Some(Rule::Unique)),
                (5, None, None),
                (6, None, None),
                (7, Some("lonely".into()), Some(Rule::Unique)),
            ]
        );
        let helper = out[2].names[0];
        assert_eq!((helper.users, helper.first, helper.last, helper.sites), (3, 5, 5, 1));
        assert_eq!((out[3].files[0].first, out[3].files[0].last), (100, 102));
        assert_eq!(out[7].files[0].first, 0);
        // The implementation file comes first.
        let mixed = vec![call(9, 0x90, 6, 5, 7), call(9, 0x91, 6, 5, 8), call(9, 0x92, 1, 0, 10)];
        let f = facts(&[reporter()], &mixed, &mut texts, 1);
        let files: Vec<&str> = f[0].files.iter().map(|l| texts.get(l.file)).collect();
        assert_eq!(files, ["w.cpp", "util.h"]);
    }

    #[test]
    fn a_unique_name_needs_the_calls_asked_for() {
        let (bytes, at) = strings(&["w.cpp", "lonely", "twice"]);
        let view = view(&bytes);
        let mut texts = Texts::new(&view, &[]);
        let call = |function: u32, name: usize, line: i64| {
            site(
                function,
                u64::from(function) * 16 + line as u64,
                &[Arg::Addr(at[name]), Arg::Addr(at[0]), Arg::Int(line)],
            )
        };
        // 0 carries its name in one call, 1 in two.
        let sites = vec![call(0, 1, 10), call(1, 2, 30), call(1, 2, 31)];
        let named = |min: u32, texts: &mut Texts<'_>| -> Vec<bool> {
            facts(&[reporter()], &sites, texts, min).iter().map(|f| f.chosen.is_some()).collect()
        };
        assert_eq!(named(1, &mut texts), [true, true]);
        assert_eq!(named(2, &mut texts), [false, true]);
    }

    #[test]
    fn overlapping_lines_are_one_function() {
        let (bytes, at) = strings(&["w.cpp", "get"]);
        let view = view(&bytes);
        let mut texts = Texts::new(&view, &[]);
        let call = |function: u32, line: i64| {
            site(function, u64::from(function), &[Arg::Addr(at[1]), Arg::Addr(at[0]), Arg::Int(line)])
        };
        // 0 holds lines 10..20, 1 a copy of line 15: one source function, two users.
        let sites = vec![call(0, 10), call(0, 20), call(1, 15)];
        let f = facts(&[reporter()], &sites, &mut texts, 1);
        assert!(f.iter().all(|f| f.chosen.is_none() && f.names[0].users == 2));
        // A call without its line puts every function of the name in one group.
        let sites = vec![call(0, 10), call(1, 900), call(2, 0)];
        let f = facts(&[reporter()], &sites, &mut texts, 1);
        assert!(f.iter().all(|f| f.names[0].users == 3));
    }
}
