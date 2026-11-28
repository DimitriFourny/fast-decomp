//! Measuring what the files name against a PDB (`libsig match --truth`): per class of code
//! (the library of the function's object), the functions named right, named wrong, given
//! candidates, left unnamed.

use std::fmt::Write as _;

use fd_discover::{FuncId, Program};
use fd_names::pdb::PdbModules;

use crate::build::{ModuleClass, module_class};
use crate::file::SigFile;
use crate::matcher::Matches;

/// The truth at one function: its names and class.
pub struct Truth {
    /// Per function id: the PDB's names at its entry, and the class of its module (`None`: no
    /// name or no module).
    pub functions: Vec<Option<(Vec<String>, Class)>>,
}

/// The classes counted apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    Crt,
    Cxx,
    ThirdParty,
    /// The program's own objects: a C++ standard library name (a template instance compiled
    /// into them).
    OwnStd,
    Own,
}

impl Class {
    pub const ALL: [Class; 5] = [Class::Crt, Class::Cxx, Class::ThirdParty, Class::OwnStd, Class::Own];

    pub fn name(self) -> &'static str {
        match self {
            Class::Crt => "crt",
            Class::Cxx => "cxx",
            Class::ThirdParty => "third-party",
            Class::OwnStd => "own std",
            Class::Own => "own",
        }
    }
}

/// Names of the C++ standard library and runtime helpers (`msvcpe.STD_PREFIXES`), by the
/// demangled form.
const STD_PREFIXES: &[&str] = &[
    "std::",
    "stdext::",
    "Concurrency::",
    "concurrency::",
    "__std_",
    "__crt_",
    "_Init_",
    "__acrt_",
    "__vcrt_",
    "__scrt_",
    "`std::",
];

/// Whether `name` is the C++ standard library's or a runtime helper's (by its demangled form):
/// in a program's own objects, a template instance or inline function of the library.
pub fn is_std_name(demangler: &mut fd_names::Demangler, name: &str) -> bool {
    let n = demangler.demangle(name, fd_names::Format::Pe);
    let short = n.short.trim_start_matches(['`', '\'']);
    STD_PREFIXES.iter().any(|p| n.short.starts_with(p) || short.starts_with(p))
}

impl Truth {
    pub fn new(program: &Program, names: &[(u64, Vec<String>)], modules: &PdbModules) -> Truth {
        let mut demangler = fd_names::Demangler::new();
        let functions = program
            .functions()
            .map(|f| {
                if f.thunk_import().is_some() {
                    return None;
                }
                let va = f.entry().0;
                let at = names.binary_search_by_key(&va, |e| e.0).ok()?;
                let class = match module_class(modules.module_at(va)?) {
                    ModuleClass::Crt => Class::Crt,
                    ModuleClass::Cxx => Class::Cxx,
                    ModuleClass::OtherLibrary => Class::ThirdParty,
                    ModuleClass::Own if is_std_name(&mut demangler, &names[at].1[0]) => Class::OwnStd,
                    ModuleClass::Own => Class::Own,
                    ModuleClass::Import | ModuleClass::Linker => return None,
                };
                Some((names[at].1.clone(), class))
            })
            .collect();
        Truth { functions }
    }
}

/// Counts of one class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub functions: u32,
    pub bytes: u64,
    pub right: u32,
    pub wrong: u32,
    pub right_bytes: u64,
    /// Of `right`: the name given is the truth's other spelling (`strdup` for `_strdup`, an
    /// undecorated name without `__ptr64`).
    pub spelling: u32,
    /// Of `right`: the same function under another signature (a parameter's type renamed
    /// between library builds, `write_string(…, __crt_cached_ptd_host&)` for
    /// `write_string(…, __crt_deferred_errno_cache&)`; a method made virtual).
    pub signature: u32,
    /// Given candidates, the truth among them / not.
    pub ambiguous_with: u32,
    pub ambiguous_without: u32,
    pub unnamed: u32,
}

/// The evaluation of one match.
#[derive(Clone, Debug, Default)]
pub struct Eval {
    pub by_class: Vec<(Class, Counts)>,
    /// Functions the files name that the PDB has no name or module for.
    pub named_without_truth: u32,
    /// The wrong names: (function, given, the truth's first name).
    pub wrong: Vec<(FuncId, String, String)>,
    /// Bytes of code in all functions with a truth (the share named).
    pub code_bytes: u64,
    /// Right and wrong names by evidence: code, calls, unchecked.
    pub by_evidence: [(u32, u32); 3],
    /// Right and wrong names by evidence and by bytes not masked ([`INFO_BUCKETS`]).
    pub by_info: [[(u32, u32); INFO_BUCKETS.len()]; 3],
}

/// Lower bounds of the buckets of `Eval::by_info`.
pub const INFO_BUCKETS: [u32; 9] = [0, 16, 20, 24, 32, 48, 64, 96, 128];

impl Eval {
    pub fn total(&self) -> Counts {
        let mut t = Counts::default();
        for (_, c) in &self.by_class {
            t.functions += c.functions;
            t.bytes += c.bytes;
            t.right += c.right;
            t.wrong += c.wrong;
            t.right_bytes += c.right_bytes;
            t.spelling += c.spelling;
            t.signature += c.signature;
            t.ambiguous_with += c.ambiguous_with;
            t.ambiguous_without += c.ambiguous_without;
            t.unnamed += c.unnamed;
        }
        t
    }

    /// Of the names given, the share right.
    pub fn precision(&self) -> f64 {
        let t = self.total();
        if t.right + t.wrong == 0 { 1.0 } else { f64::from(t.right) / f64::from(t.right + t.wrong) }
    }

    pub fn table(&self) -> String {
        let mut s = String::from(
            "class        functions   bytes      right  wrong  cand(+truth/-)  unnamed  recall\n",
        );
        let row = |s: &mut String, name: &str, c: &Counts| {
            let recall =
                if c.functions == 0 { 0.0 } else { 100.0 * f64::from(c.right) / f64::from(c.functions) };
            let _ = writeln!(
                s,
                "{name:<12} {:>9} {:>9} {:>8} {:>6} {:>7}/{:<7} {:>8} {:>6.1} %",
                c.functions,
                c.bytes,
                c.right,
                c.wrong,
                c.ambiguous_with,
                c.ambiguous_without,
                c.unnamed,
                recall
            );
        };
        for (class, c) in &self.by_class {
            row(&mut s, class.name(), c);
        }
        row(&mut s, "all", &self.total());
        let t = self.total();
        let [code, calls, unchecked] = self.by_evidence;
        let _ = writeln!(
            s,
            "by evidence (right/wrong): code {}/{}, calls {}/{}, unchecked {}/{}; of the right, {} by another spelling, {} under another signature",
            code.0, code.1, calls.0, calls.1, unchecked.0, unchecked.1, t.spelling, t.signature
        );
        let _ = writeln!(
            s,
            "precision {:.2} % ({} right of {} named); named code {:.2} % of the functions' bytes; {} named without a PDB name",
            100.0 * self.precision(),
            t.right,
            t.right + t.wrong,
            if self.code_bytes == 0 { 0.0 } else { 100.0 * t.right_bytes as f64 / self.code_bytes as f64 },
            self.named_without_truth
        );
        for (ev, name) in ["code", "calls", "unchecked"].iter().enumerate() {
            let _ = write!(s, "{name:>9} by bytes not masked:");
            for (k, &(right, wrong)) in self.by_info[ev].iter().enumerate() {
                let _ = write!(s, " {}+:{right}/{wrong}", INFO_BUCKETS[k]);
            }
            s.push('\n');
        }
        s
    }
}

/// Two spellings of one function's name: C names that differ only by underscores and case
/// (`strdup` and `_strdup`, `oldnames.lib`'s alias; `_Dtest` and `_dtest`), or undecorated names
/// that differ only by the `__ptr64` older compilers write.
fn same_function(a: &str, b: &str) -> bool {
    let plain = |n: &str| !n.starts_with('?') && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    // `strdup` / `_strdup`, `_Dtest` / `_dtest`, `_Dint` / `_d_int`: the UCRT's aliases.
    let fold =
        |n: &str| n.bytes().filter(|&c| c != b'_').map(|c| c.to_ascii_lowercase()).collect::<Vec<u8>>();
    if plain(a) && plain(b) && fold(a) == fold(b) {
        return true;
    }
    let squash = |n: &str| n.replace(" __ptr64", "").replace(' ', "");
    (a.contains("__ptr64") || b.contains("__ptr64")) && squash(a) == squash(b)
}

/// Two decorated C++ names of one function whose signatures differ: the same demangled name
/// once the parameter list, qualifiers and access are left out.
fn same_qualified_name(d: &mut fd_names::Demangler, a: &str, b: &str) -> bool {
    if !a.starts_with('?') || !b.starts_with('?') {
        return false;
    }
    let mut name = |n: &str| {
        let m = d.demangle(n, fd_names::Format::Pe);
        let full = m.full.to_string();
        let cut = if m.params.is_empty() { full.len() } else { full.rfind(m.params).unwrap_or(full.len()) };
        // The qualified name: after the last space outside template arguments (the result type
        // and calling convention come before it).
        let head = &full[..cut];
        let mut depth = 0i32;
        let mut start = 0;
        for (i, c) in head.char_indices() {
            match c {
                '<' | '(' => depth += 1,
                '>' | ')' => depth -= 1,
                ' ' if depth == 0 => start = i + 1,
                _ => {}
            }
        }
        head[start..].to_string()
    };
    let (x, y) = (name(a), name(b));
    !x.is_empty() && x == y
}

/// Compares `matches` with the truth.
pub fn evaluate(
    program: &Program,
    files: &[&SigFile],
    matches: &Matches,
    truth: &Truth,
    sigs: Option<&crate::sig::ProgramSigs>,
) -> Eval {
    let mut counts: Vec<(Class, Counts)> = Class::ALL.iter().map(|&c| (c, Counts::default())).collect();
    let mut eval = Eval::default();
    let mut demangler = fd_names::Demangler::new();
    for f in program.functions() {
        let id = f.id();
        let Some(Some((names, class))) = truth.functions.get(id.index()) else {
            if matches.named(id).is_some() {
                eval.named_without_truth += 1;
            }
            continue;
        };
        let bytes = f.code_size();
        eval.code_bytes += bytes;
        let c = &mut counts[Class::ALL.iter().position(|x| x == class).unwrap_or(0)].1;
        c.functions += 1;
        c.bytes += bytes;
        if let Some(named) = matches.named(id) {
            let file = files[usize::from(named.file)];
            let given = file.entry(named.entry).map_or("", |e| file.name(e.name));
            let ev = match named.evidence {
                crate::matcher::Evidence::Code => 0,
                crate::matcher::Evidence::Calls(_) => 1,
                crate::matcher::Evidence::Unchecked => 2,
            };
            let info =
                sigs.and_then(|s| s.sigs.get(id.index())).map_or(0, |s| s.len.saturating_sub(s.masked));
            let bucket = INFO_BUCKETS.iter().rposition(|&b| info >= b).unwrap_or(0);
            if names.iter().any(|n| n == given) {
                c.right += 1;
                c.right_bytes += bytes;
                eval.by_evidence[ev].0 += 1;
                eval.by_info[ev][bucket].0 += 1;
            } else if names.iter().any(|n| same_function(n, given)) {
                c.right += 1;
                c.spelling += 1;
                c.right_bytes += bytes;
                eval.by_evidence[ev].0 += 1;
                eval.by_info[ev][bucket].0 += 1;
            } else if names.iter().any(|n| same_qualified_name(&mut demangler, n, given)) {
                c.right += 1;
                c.signature += 1;
                c.right_bytes += bytes;
                eval.by_evidence[ev].0 += 1;
                eval.by_info[ev][bucket].0 += 1;
            } else {
                c.wrong += 1;
                eval.by_evidence[ev].1 += 1;
                eval.by_info[ev][bucket].1 += 1;
                eval.wrong.push((id, given.to_string(), names[0].clone()));
            }
        } else if let Some((cands, _)) = matches.candidates(id) {
            let with = cands.iter().any(|&(k, n)| names.iter().any(|t| t == files[usize::from(k)].name(n)));
            if with {
                c.ambiguous_with += 1;
            } else {
                c.ambiguous_without += 1;
            }
        } else {
            c.unnamed += 1;
        }
    }
    eval.by_class = counts;
    eval
}
