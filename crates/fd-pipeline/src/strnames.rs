//! Names and source files from the program's reporter calls (`docs/NAMES.md`, "Names from
//! strings"): the session's [`StringNames`], how a string-derived name combines with the class
//! model's, the header lines, the `index.tsv` columns and the reporters' report.

use std::fmt::Write as _;

use fd_classes::{ClassIndex, DerivedName};
use fd_discover::{FuncId, Program};
use fd_image::{Abi, Image};
use fd_names::strnames::{Callee, FunctionFacts, Input, Role, SYSV, StringNames, WIN64, function_text};

use crate::session::Session;
use crate::text::comment;

/// Candidates a header lists, at most.
const MAX_CANDIDATES: usize = 8;
/// Files a header lists, at most.
const MAX_FILES: usize = 8;

/// Scans the session's program (on the current pool).
pub(crate) fn build(
    image: &Image,
    program: &Program,
    view: &fd_data::View<'_>,
    runs: &[fd_data::Run],
) -> StringNames {
    let convention = if image.abi() == Abi::Win64 { WIN64 } else { SYSV };
    StringNames::build(&Input { view, runs, program, convention })
}

/// The counters of the session's string names.
pub(crate) fn counts(session: &Session) -> crate::stats::StringCounts {
    let strings = session.string_names();
    let names = session.names();
    let (from_sub, from_vtable) = session.strings_named.get().copied().unwrap_or_default();
    let unnamed = (0..session.program().num_functions() as u32)
        .filter(|&i| matches!(names.function(FuncId::from_u32(i)), crate::names::FuncName::Sub(_)))
        .count() as u64;
    let s = strings.stats;
    crate::stats::StringCounts {
        reporters: strings.reporters.len() as u64,
        reporter_calls: u64::from(s.reporter_sites),
        functions_with_file: u64::from(s.functions_with_file),
        named: u64::from(s.functions_named),
        named_from_sub: u64::from(from_sub),
        named_from_vtable: u64::from(from_vtable),
        candidates_only: u64::from(s.functions_with_candidates),
        unnamed,
    }
}

/// How a function's string-derived name is shown: `display` (`Control::get_minimum_size`) and
/// the text its identifier is spelled from.
pub(crate) struct Spelled {
    pub display: String,
    /// The class the class model gave the name (`Control` from `Control::vf91`).
    pub class_from_vtable: bool,
}

/// The name function `id` gets from its strings, given the class model's name for it
/// (`derived`): the string's qualified name, short (`Foo<…>::bar`); an unqualified one inside
/// the class of the virtual slot the class model found (`Control` + `get_minimum_size`). `None`
/// when the strings name nothing, or when the class model's name is a constructor, destructor or
/// thunk (it says what the function is; a string there is code inlined into it).
pub(crate) fn spell(
    strings: &StringNames,
    classes: &ClassIndex,
    id: FuncId,
    derived: Option<DerivedName>,
) -> Option<Spelled> {
    let facts = strings.of(id)?;
    let name = facts.name()?;
    let text = function_text(strings.text(name.text))?;
    let mut display = String::new();
    let mut class_from_vtable = false;
    match derived {
        None => {}
        Some(DerivedName::Virtual { class, .. }) => {
            if text.scope().is_none()
                && let Some(c) = classes.get(class)
            {
                display.push_str(&c.name);
                display.push_str("::");
                class_from_vtable = true;
            }
        }
        Some(DerivedName::Structor { .. } | DerivedName::Thunk { .. }) => return None,
    }
    fd_names::abbreviate(text.qualified, &mut display);
    Some(Spelled { display, class_from_vtable })
}

/// The class the class model's vtable slot gave function `id`'s string-derived name, if it
/// did.
fn vtable_class(session: &Session, id: FuncId) -> Option<&str> {
    let classes = session.class_index();
    let entry = session.program().function(id).entry().0;
    let derived = classes.derived_name(entry)?;
    let spelled = spell(session.string_names(), classes, id, Some(derived))?;
    let DerivedName::Virtual { class, .. } = derived else { return None };
    if !spelled.class_from_vtable {
        return None;
    }
    classes.get(class).map(|c| &*c.name)
}

fn push_lines(out: &mut String, first: u32, last: u32) {
    if first == 0 {
        return;
    }
    let _ = write!(out, ":{first}");
    if last > first {
        let _ = write!(out, "-{last}");
    }
}

/// The header lines of function `id`: its source files and lines, what its name comes from,
/// the other names its calls carry.
pub(crate) fn header(out: &mut String, session: &Session, id: FuncId) {
    let strings = session.string_names();
    let Some(facts) = strings.of(id) else { return };
    out.push_str(" * source (likely, from ");
    let _ = write!(out, "{} reporter call{}): ", facts.sites, if facts.sites == 1 { "" } else { "s" });
    for (i, f) in facts.files.iter().take(MAX_FILES).enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        comment(out, strings.text(f.file));
        push_lines(out, f.first, f.last);
    }
    if facts.files.len() > MAX_FILES {
        let _ = write!(out, " (+{})", facts.files.len() - MAX_FILES);
    }
    out.push('\n');
    if let Some(name) = facts.name() {
        let names = session.names();
        let source = names.function_name(id).source;
        out.push_str(" * name from strings (likely, ");
        out.push_str(facts.rule().map_or("", |r| r.name()));
        out.push_str("): \"");
        comment(out, strings.text(name.text));
        out.push_str("\" in ");
        comment(out, strings.text(name.file));
        push_lines(out, name.first, name.last);
        if source != Some(crate::names::NameSource::String) {
            out.push_str("; not used: the function has a name of its own");
        } else if let Some(class) = vtable_class(session, id) {
            out.push_str("; class ");
            comment(out, class);
            out.push_str(" from its vtable slot");
        }
        out.push('\n');
        if let Some(f) = function_text(strings.text(name.text))
            && f.params.is_some()
        {
            out.push_str(" * signature (string, likely): ");
            comment(out, strings.text(name.text));
            out.push('\n');
        }
    }
    candidates(out, strings, facts);
}

/// ` * contains code of (likely): push_back (core/templates/vector.h:64), …`: the names the
/// calls carry other than the chosen one.
fn candidates(out: &mut String, strings: &StringNames, facts: &FunctionFacts) {
    let chosen = facts.chosen.map(|c| c.0);
    let others: Vec<usize> = (0..facts.names.len()).filter(|&i| Some(i) != chosen).collect();
    if others.is_empty() {
        return;
    }
    out.push_str(if chosen.is_some() {
        " * also contains code of (likely, inlined):"
    } else {
        " * contains code of (likely; no name: none is this function's alone):"
    });
    for (i, &k) in others.iter().take(MAX_CANDIDATES).enumerate() {
        let n = &facts.names[k];
        out.push_str(if i == 0 { " " } else { ", " });
        match function_text(strings.text(n.text)) {
            Some(f) => fd_names::abbreviate(f.qualified, out),
            None => comment(out, strings.text(n.text)),
        }
        out.push_str(" (");
        comment(out, strings.text(n.file));
        push_lines(out, n.first, n.last);
        if n.users > 1 {
            let _ = write!(out, ", in {} functions", n.users);
        }
        out.push(')');
    }
    if others.len() > MAX_CANDIDATES {
        let _ = write!(out, " (+{})", others.len() - MAX_CANDIDATES);
    }
    out.push('\n');
}

/// The `index.tsv` columns `source_file`, `source_lines`, `other_files` of function `id`.
pub(crate) fn index_columns(session: &Session, id: FuncId, out: &mut String) {
    out.clear();
    let strings = session.string_names();
    let Some(facts) = strings.of(id) else {
        out.push_str("-\t-\t-");
        return;
    };
    let Some(first) = facts.files.first() else {
        out.push_str("-\t-\t-");
        return;
    };
    out.push_str(&tsv(strings.text(first.file)));
    out.push('\t');
    if first.first == 0 {
        out.push('-');
    } else {
        let _ = write!(out, "{}", first.first);
        if first.last > first.first {
            let _ = write!(out, "-{}", first.last);
        }
    }
    out.push('\t');
    if facts.files.len() == 1 {
        out.push('-');
    }
    for (i, f) in facts.files.iter().skip(1).enumerate() {
        if i > 0 {
            out.push(';');
        }
        out.push_str(&tsv(strings.text(f.file)));
        push_lines(out, f.first, f.last);
    }
}

fn tsv(text: &str) -> String {
    text.chars().map(|c| if matches!(c, '\t' | '\n' | '\r' | ';') { ' ' } else { c }).collect()
}

/// The functions whose source files (any of them) contain `pattern` (ASCII case ignored), by
/// address.
pub fn functions_from_source(session: &Session, pattern: &str) -> Vec<FuncId> {
    let strings = session.string_names();
    let pattern = pattern.to_ascii_lowercase();
    strings
        .functions
        .iter()
        .filter(|f| f.files.iter().any(|l| strings.text(l.file).to_ascii_lowercase().contains(&pattern)))
        .map(|f| f.function)
        .collect()
}

/// The primary source file of function `id` with its lines (`scene/gui/control.cpp:1689-1702`),
/// when its reporter calls name one.
pub fn source_of(session: &Session, id: FuncId) -> Option<String> {
    let strings = session.string_names();
    let first = strings.of(id)?.files.first()?;
    let mut out = strings.text(first.file).to_string();
    push_lines(&mut out, first.first, first.last);
    Some(out)
}

/// The reporters of the image and their argument roles, as a table (the `functions
/// --reporters` report).
pub fn write_reporters(session: &Session, out: &mut String) {
    let strings = session.string_names();
    let s = strings.stats;
    let _ = writeln!(
        out,
        "# {} reporters; {} strings read as source paths, {} functions reference one, {} calls pass one, {} reporter calls",
        strings.reporters.len(),
        s.path_strings,
        s.candidates,
        s.path_sites,
        s.reporter_sites
    );
    let _ = writeln!(
        out,
        "# functions: {} with a source file, {} named, {} with candidate names only",
        s.functions_with_file, s.functions_named, s.functions_with_candidates
    );
    out.push_str(
        "# roles: position:role(paths/lines/strings/function names/distinct values over the calls)\n",
    );
    out.push_str("reporter\taddress\tcalls\tfile_calls\tcallers\tfile\tline\tfunction\troles\n");
    let names = session.names();
    for r in &strings.reporters {
        let (name, va) = match r.callee {
            Callee::Function(f) => {
                let mut n = String::new();
                crate::text::display_name(&mut n, names, f);
                (n, session.program().function(f).entry().to_string())
            }
            Callee::Import(i) => match session.image().import_by_index(i) {
                Some(import) => (crate::names::ImportName::of(import).to_string(), "(import)".to_string()),
                None => ("(import)".to_string(), "-".to_string()),
            },
        };
        let pos = |p: Option<usize>| p.map_or_else(|| "-".to_string(), |k| k.to_string());
        let _ = write!(
            out,
            "{}\t{va}\t{}\t{}\t{}\t{}\t{}\t{}\t",
            tsv(&name),
            r.calls,
            r.sites,
            r.callers,
            r.file,
            pos(r.line),
            pos(r.function)
        );
        let mut first = true;
        for (k, role) in r.roles.iter().enumerate() {
            let st = r.stats[k];
            if *role == Role::Other && st.strings == 0 && st.lines == 0 {
                continue;
            }
            if !first {
                out.push(' ');
            }
            first = false;
            let _ = write!(
                out,
                "{k}:{}({}/{}/{}/{}/{})",
                role.name(),
                st.paths,
                st.lines,
                st.strings,
                st.functions,
                st.distinct
            );
        }
        out.push('\n');
    }
}
