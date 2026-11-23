//! Reporters: the functions and imports a program passes its source locations to, and what
//! each argument position of theirs holds.
//!
//! A callee is a **reporter** when one argument position holds a source path at
//! [`MIN_SITES`] calls or more, from [`MIN_CALLERS`] functions or more, and at
//! [`PATH_SHARE`] of all its calls or more (discovery's call sites and tail calls: a `printf`
//! that some calls give `__FILE__` is not one). Over the calls that pass the path there:
//!
//! - **line**: a position holding an integer from 1 to [`MAX_LINE`] at [`LINE_SHARE`] of them,
//!   with at least two values when there are [`MIN_SITES`] calls (of several, the one with the
//!   most distinct values: a level or a flag takes few);
//! - **function**: a position holding a string that reads as a function's name
//!   ([`function_text`]) at [`FUNCTION_SHARE`] of them, with at least two values when there
//!   are [`MIN_SITES`] calls (the best one when several qualify);
//! - **message**: a position holding some other string at [`MESSAGE_SHARE`] of them;
//! - **other**: anything else.

use rustc_hash::FxHashMap;

use fd_discover::{FuncId, Program};

use fd_data::View;
use fd_data::strings::{self, Encoding, Run};

use super::scan::{Arg, Callee, MAX_ARGS, Site, read_text};
use super::text::{function_text, source_path};

/// Calls that pass a path at one position, at least.
pub const MIN_SITES: u32 = 4;
/// Functions those calls are in, at least.
pub const MIN_CALLERS: u32 = 2;
/// Share of all the callee's calls that pass the path, at least.
pub const PATH_SHARE: f64 = 0.5;
/// Share of the path calls with a line number at the line position, at least.
pub const LINE_SHARE: f64 = 0.8;
/// Largest line number.
pub const MAX_LINE: i64 = 1_000_000;
/// Share of the path calls with a function's name at the function position, at least.
pub const FUNCTION_SHARE: f64 = 0.8;
/// Share of the path calls with a string at a message position, at least.
pub const MESSAGE_SHARE: f64 = 0.5;

/// What an argument position of a reporter holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    File,
    Line,
    Function,
    Message,
    #[default]
    Other,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::File => "file",
            Role::Line => "line",
            Role::Function => "function",
            Role::Message => "message",
            Role::Other => "other",
        }
    }
}

/// The counts behind one position's role, over the calls that pass the path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PositionStats {
    pub paths: u32,
    /// Integers from 1 to [`MAX_LINE`].
    pub lines: u32,
    pub strings: u32,
    /// Strings that read as a function's name.
    pub functions: u32,
    /// Distinct values (integers, or string texts).
    pub distinct: u32,
}

/// A reporter and what its argument positions hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Reporter {
    pub callee: Callee,
    /// All its calls in the program.
    pub calls: u32,
    /// The calls that pass a path at the file position.
    pub sites: u32,
    /// The functions those calls are in.
    pub callers: u32,
    pub file: usize,
    pub line: Option<usize>,
    pub function: Option<usize>,
    pub roles: [Role; MAX_ARGS],
    pub stats: [PositionStats; MAX_ARGS],
}

/// How many calls and tail calls `callee` has in the whole program: an import's sites, or
/// the call sites of its callers that go to it and their tail edges to it.
fn call_count(program: &Program, callee: Callee) -> u32 {
    match callee {
        Callee::Import(import) => program.import_sites().filter(|&(_, i)| i == import).count() as u32,
        Callee::Function(id) => {
            let entry = program.function(id).entry();
            let mut callers: Vec<FuncId> = program.callers(id).iter().map(|e| e.function()).collect();
            callers.dedup();
            let calls: usize = callers
                .iter()
                .map(|&c| {
                    program
                        .function(c)
                        .call_sites()
                        .filter(|&(site, target)| target == Some(entry) && program.import_at(site).is_none())
                        .count()
                })
                .sum();
            let tails = program.callers(id).iter().filter(|e| e.is_tail()).count();
            (calls + tails) as u32
        }
    }
}

fn share(count: u32, total: u32) -> f64 {
    if total == 0 { 0.0 } else { f64::from(count) / f64::from(total) }
}

/// The reporters among the callees of `sites` (sorted by callee then address), by callee.
pub(crate) fn find(program: &Program, sites: &[Site], texts: &mut Texts<'_>) -> Vec<Reporter> {
    // The callees with enough calls that pass a path to be one, and their calls (counted in
    // parallel: a callee's callers can be thousands).
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    while start < sites.len() {
        let callee = sites[start].callee;
        let end = start + sites[start..].partition_point(|s| s.callee == callee);
        if end - start >= MIN_SITES as usize {
            groups.push((start, end));
        }
        start = end;
    }
    let counts: Vec<u32> = {
        use rayon::prelude::*;
        groups.par_iter().map(|&(start, _)| call_count(program, sites[start].callee)).collect()
    };
    let mut out = Vec::new();
    for (&(start, end), &calls) in groups.iter().zip(&counts) {
        if let Some(r) = classify(sites[start].callee, calls, &sites[start..end], texts) {
            out.push(r);
        }
    }
    out
}

/// Whether `arg` is a source path (and its text id).
pub(crate) fn path_of(arg: Arg, texts: &mut Texts<'_>) -> Option<u32> {
    texts.text(arg).filter(|&id| texts.is_path(id))
}

pub(crate) fn line_of(arg: Arg) -> Option<u32> {
    match arg {
        Arg::Int(n) if (1..=MAX_LINE).contains(&n) => Some(n as u32),
        _ => None,
    }
}

fn classify(callee: Callee, calls: u32, sites: &[Site], texts: &mut Texts<'_>) -> Option<Reporter> {
    // The file position: the one with the most paths.
    let mut paths = [0u32; MAX_ARGS];
    for site in sites {
        for (k, &arg) in site.args.iter().enumerate() {
            if path_of(arg, texts).is_some() {
                paths[k] += 1;
            }
        }
    }
    let (file, &count) = paths.iter().enumerate().max_by_key(|&(k, &n)| (n, std::cmp::Reverse(k)))?;
    if count < MIN_SITES || share(count, calls.max(count)) < PATH_SHARE {
        return None;
    }
    let with_path: Vec<&Site> = sites.iter().filter(|s| path_of(s.args[file], texts).is_some()).collect();
    let mut callers: Vec<FuncId> = with_path.iter().map(|s| s.function).collect();
    callers.dedup();
    if (callers.len() as u32) < MIN_CALLERS {
        return None;
    }
    let n = with_path.len() as u32;
    let mut stats = [PositionStats::default(); MAX_ARGS];
    let mut values: Vec<u64> = Vec::new();
    for (k, s) in stats.iter_mut().enumerate() {
        values.clear();
        for site in &with_path {
            let arg = site.args[k];
            if line_of(arg).is_some() {
                s.lines += 1;
            }
            if let Arg::Int(v) = arg {
                values.push(v as u64);
            }
            if let Some(id) = texts.text(arg) {
                s.strings += 1;
                values.push(u64::from(id) | 1 << 63);
                if texts.is_path(id) {
                    s.paths += 1;
                }
                if texts.is_function(id) {
                    s.functions += 1;
                }
            }
        }
        values.sort_unstable();
        values.dedup();
        s.distinct = values.len() as u32;
    }
    let varied = |s: &PositionStats| n < MIN_SITES || s.distinct >= 2;
    let mut roles = [Role::Other; MAX_ARGS];
    roles[file] = Role::File;
    let line = (0..MAX_ARGS)
        .filter(|&k| k != file && share(stats[k].lines, n) >= LINE_SHARE && varied(&stats[k]))
        .max_by_key(|&k| (stats[k].distinct, stats[k].lines, std::cmp::Reverse(k)));
    if let Some(k) = line {
        roles[k] = Role::Line;
    }
    let function = (0..MAX_ARGS)
        .filter(|&k| {
            roles[k] == Role::Other && share(stats[k].functions, n) >= FUNCTION_SHARE && varied(&stats[k])
        })
        .max_by_key(|&k| (stats[k].functions, std::cmp::Reverse(k)));
    if let Some(k) = function {
        roles[k] = Role::Function;
    }
    for k in 0..MAX_ARGS {
        if roles[k] == Role::Other && share(stats[k].strings, n) >= MESSAGE_SHARE {
            roles[k] = Role::Message;
        }
    }
    Some(Reporter {
        callee,
        calls,
        sites: n,
        callers: callers.len() as u32,
        file,
        line,
        function,
        roles,
        stats,
    })
}

/// The texts the arguments address, read once and interned (equal texts, one id), with what
/// they read as.
pub(crate) struct Texts<'a> {
    view: &'a View<'a>,
    runs: &'a [Run],
    by_address: FxHashMap<u64, Option<u32>>,
    by_text: FxHashMap<String, u32>,
    pub texts: Vec<String>,
    /// Per text: a source path, a function's name.
    kinds: Vec<(bool, bool)>,
    buf: String,
}

impl<'a> Texts<'a> {
    pub fn new(view: &'a View<'a>, runs: &'a [Run]) -> Self {
        Texts {
            view,
            runs,
            by_address: FxHashMap::default(),
            by_text: FxHashMap::default(),
            texts: Vec::new(),
            kinds: Vec::new(),
            buf: String::new(),
        }
    }

    /// Reads the texts of every address the arguments of `sites` hold, in parallel (on the
    /// current pool); ids are given in address order.
    pub fn read_all(&mut self, sites: &[Site]) {
        use rayon::prelude::*;
        let mut addrs: Vec<u64> = sites
            .iter()
            .flat_map(|s| s.args.iter())
            .filter_map(|a| match *a {
                Arg::Addr(va) => Some(va),
                _ => None,
            })
            .collect();
        addrs.par_sort_unstable();
        addrs.dedup();
        let (view, runs) = (self.view, self.runs);
        let read: Vec<Option<String>> = addrs
            .par_iter()
            .map(|&va| {
                let wide = strings::run_containing(runs, va).is_some_and(|r| r.encoding == Encoding::Utf16);
                let mut text = String::new();
                read_text(view, va, wide, &mut text).then_some(text)
            })
            .collect();
        self.by_address.reserve(addrs.len());
        for (va, text) in addrs.into_iter().zip(read) {
            let id = text.map(|t| self.intern(&t));
            self.by_address.insert(va, id);
        }
    }

    /// The text `arg` addresses: an address in a mapping that is not writable, UTF-16 when a
    /// UTF-16 run holds it, else UTF-8.
    pub fn text(&mut self, arg: Arg) -> Option<u32> {
        let Arg::Addr(va) = arg else { return None };
        if let Some(&known) = self.by_address.get(&va) {
            return known;
        }
        let wide = strings::run_containing(self.runs, va).is_some_and(|r| r.encoding == Encoding::Utf16);
        let mut buf = std::mem::take(&mut self.buf);
        let found = read_text(self.view, va, wide, &mut buf).then(|| self.intern(&buf));
        self.buf = buf;
        self.by_address.insert(va, found);
        found
    }

    pub fn get(&self, id: u32) -> &str {
        self.texts.get(id as usize).map_or("", String::as_str)
    }

    pub fn is_path(&self, id: u32) -> bool {
        self.kinds.get(id as usize).is_some_and(|k| k.0)
    }

    pub fn is_function(&self, id: u32) -> bool {
        self.kinds.get(id as usize).is_some_and(|k| k.1)
    }

    /// The id of `text`.
    pub fn intern(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.by_text.get(text) {
            return id;
        }
        let id = self.texts.len() as u32;
        self.texts.push(text.to_string());
        self.kinds.push((source_path(text).is_some(), function_text(text).is_some()));
        self.by_text.insert(text.to_string(), id);
        id
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use fd_image::Perm;

    /// A read-only region at 0x1000 holding `texts`, NUL-terminated, and their addresses.
    pub(crate) fn strings(texts: &[&str]) -> (Vec<u8>, Vec<u64>) {
        let mut bytes = Vec::new();
        let mut at = Vec::new();
        for t in texts {
            at.push(0x1000 + bytes.len() as u64);
            bytes.extend_from_slice(t.as_bytes());
            bytes.push(0);
        }
        (bytes, at)
    }

    pub(crate) fn view(bytes: &[u8]) -> View<'_> {
        View::new(0).with_region(0x1000, bytes.len() as u64, bytes, Perm::R)
    }

    pub(crate) fn site(function: u32, va: u64, args: &[Arg]) -> Site {
        let mut all = [Arg::Unknown; MAX_ARGS];
        all[..args.len()].copy_from_slice(args);
        Site {
            function: FuncId::from_u32(function),
            va,
            callee: Callee::Function(FuncId::from_u32(99)),
            tail: false,
            args: all,
        }
    }

    #[test]
    fn roles_of_an_error_function() {
        let (bytes, at) =
            strings(&["scene/gui/control.cpp", "get_size", "set_size", "Condition is true.", "x.h"]);
        let view = view(&bytes);
        let mut texts = Texts::new(&view, &[]);
        let sites: Vec<Site> = (0..6)
            .map(|i| {
                let name = if i % 2 == 0 { at[1] } else { at[2] };
                let file = if i == 5 { at[4] } else { at[0] };
                site(
                    i / 2,
                    0x10 * u64::from(i),
                    &[
                        Arg::Addr(name),
                        Arg::Addr(file),
                        Arg::Int(100 + i64::from(i)),
                        Arg::Addr(at[3]),
                        Arg::Int(1),
                    ],
                )
            })
            .collect();
        let r = classify(sites[0].callee, 6, &sites, &mut texts).expect("a reporter");
        assert_eq!((r.file, r.line, r.function), (1, Some(2), Some(0)));
        assert_eq!(&r.roles[..5], &[Role::Function, Role::File, Role::Line, Role::Message, Role::Other]);
        assert_eq!(r.stats[1], PositionStats { paths: 6, lines: 0, strings: 6, functions: 0, distinct: 2 });
        // A constant flag is in the line range but takes one value: no line.
        assert_eq!(r.stats[4].lines, 6);
        assert_eq!(r.stats[4].distinct, 1);
        // Most of its calls pass no path: not a reporter.
        assert!(classify(sites[0].callee, 13, &sites, &mut texts).is_none());
        // Too few calls, or all from one function.
        assert!(classify(sites[0].callee, 3, &sites[..3], &mut texts).is_none());
        let one: Vec<Site> = sites.iter().map(|s| Site { function: FuncId::from_u32(0), ..*s }).collect();
        assert!(classify(one[0].callee, 6, &one, &mut texts).is_none());
    }

    #[test]
    fn the_line_is_the_most_varied_position() {
        let (bytes, at) = strings(&["a.c"]);
        let view = view(&bytes);
        let mut texts = Texts::new(&view, &[]);
        // A level (2 values) before the file, the line (6 values) after it.
        let sites: Vec<Site> = (0..6)
            .map(|i| {
                site(
                    i,
                    u64::from(i),
                    &[Arg::Int(1 + i64::from(i % 2)), Arg::Addr(at[0]), Arg::Int(40 + i64::from(i))],
                )
            })
            .collect();
        let r = classify(sites[0].callee, 6, &sites, &mut texts).expect("a reporter");
        assert_eq!((r.file, r.line, r.function), (1, Some(2), None));
        assert_eq!(r.roles[0], Role::Other);
    }

    #[test]
    fn texts_are_read_once_and_classified() {
        let (bytes, at) = strings(&["dir\\file.cpp", "Foo::bar", "not a name"]);
        let view = view(&bytes);
        let mut texts = Texts::new(&view, &[]);
        let ids: Vec<u32> = at.iter().map(|&va| texts.text(Arg::Addr(va)).expect("a text")).collect();
        assert!(texts.is_path(ids[0]) && !texts.is_function(ids[0]));
        assert!(texts.is_function(ids[1]) && !texts.is_path(ids[1]));
        assert!(!texts.is_function(ids[2]) && !texts.is_path(ids[2]));
        assert_eq!(texts.text(Arg::Addr(at[1])), Some(ids[1]));
        assert_eq!(texts.text(Arg::Int(5)), None);
        // Outside any mapping, or not terminated within the mapping.
        assert_eq!(texts.text(Arg::Addr(0x10)), None);
        let unterminated = b"abc";
        let v2 = View::new(0).with_region(0x1000, 3, unterminated, Perm::R);
        let mut t2 = Texts::new(&v2, &[]);
        assert_eq!(t2.text(Arg::Addr(0x1000)), None);
        // Writable memory holds no constant string.
        let v3 = View::new(0).with_region(0x1000, bytes.len() as u64, &bytes, Perm::R.union(Perm::W));
        let mut t3 = Texts::new(&v3, &[]);
        assert_eq!(t3.text(Arg::Addr(at[0])), None);
    }
}
