//! From reporter calls to facts about the functions that make them: the source files and
//! lines they name, and the function name, when the rules can tell it.
//!
//! The function-name argument names the function *whose source text holds the reporting
//! macro*: after inlining, a function's calls also carry the names of the functions inlined
//! into it. A name is identified by its file and its text (`scene/gui/control.cpp` +
//! `get_minimum_size`; a `__PRETTY_FUNCTION__` text tells overloads apart); its **users** are
//! the functions whose calls carry it. A function is named:
//!
//! - [`Rule::Unique`]: its calls carry one name, and no other function's do;
//! - [`Rule::UniqueAmong`]: they carry several, and exactly one of them no other function's
//!   calls carry (the others are inlined helpers);
//!
//! Otherwise the function gets no name; its header lists the candidates. (Two more rules were
//! measured and dropped for their precision, `docs/NAMES.md`: the last name in file order among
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
pub(crate) fn facts(reporters: &[Reporter], sites: &[Site], texts: &mut Texts<'_>) -> Vec<FunctionFacts> {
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
    // Users of each (file, name).
    let mut users: FxHashMap<(u32, u32), u32> = FxHashMap::default();
    {
        let mut last: Option<(FuncId, u32, u32)> = None;
        for s in &said {
            let Some(name) = s.name else { continue };
            if last != Some((s.function, s.file, name)) {
                *users.entry((s.file, name)).or_default() += 1;
                last = Some((s.function, s.file, name));
            }
        }
    }
    let mut out: Vec<FunctionFacts> = Vec::new();
    let mut start = 0;
    while start < said.len() {
        let function = said[start].function;
        let end = start + said[start..].partition_point(|s| s.function == function);
        out.push(function_facts(function, &said[start..end], &users));
        start = end;
    }
    out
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

fn function_facts(function: FuncId, said: &[Said], users: &FxHashMap<(u32, u32), u32>) -> FunctionFacts {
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
                users: users.get(&(s.file, name)).copied().unwrap_or(1),
            }),
        }
    }
    // Implementation files first, then by the number of calls, then by text order.
    files.sort_by_key(|f| (!f.implementation, std::cmp::Reverse(f.sites), f.file));
    let unique: Vec<usize> = (0..names.len()).filter(|&i| names[i].users == 1).collect();
    let chosen = match (names.len(), unique.as_slice()) {
        (1, [only]) => Some((*only, Rule::Unique)),
        (_, [only]) => Some((*only, Rule::UniqueAmong)),
        _ => None,
    };
    let sites = said.len() as u32;
    FunctionFacts { function, files, names, chosen, sites }
}
