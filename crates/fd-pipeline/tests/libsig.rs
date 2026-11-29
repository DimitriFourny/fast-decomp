//! Library recognition end to end on host-built ELF fixtures: a signature file built from a
//! program with symbols and the static archive that defines its library functions, merged,
//! then matched in another, stripped program that links the same library code
//! (docs/internals/LIBID.md).

use std::path::{Path, PathBuf};
use std::process::Command;

use fd_pipeline::fd_libid::file::{SigFile, merge};
use fd_pipeline::libsig::LibsigOptions;
use fd_pipeline::{NameSource, Options, Selector, Session};

/// The library: functions long enough to be named by their code (or that read a constant
/// table), one that calls others (named by its call context), two of identical code (named by
/// nothing: the code cannot tell them apart), one tiny one (below the length rule).
const LIB: &str = r#"
#define NOINLINE __attribute__((noinline))
NOINLINE int lib_sum(const int *a, int n) { int s = 0; for (int i = 0; i < n; i++) s += a[i] * (i + 1); return s; }
static const int lib_weights[8] = {3, 1, 4, 1, 5, 9, 2, 6};
NOINLINE int lib_count(const char *s, char c) { int k = 0; while (*s) { if (*s == c) k += lib_weights[*s & 7]; s++; } return k; }
NOINLINE long lib_hash(const char *s) { long h = 5381; while (*s) h = h * 33 + (unsigned char)*s++; return h ^ (h >> 7); }
NOINLINE int lib_twice(const int *a, int n) { return lib_sum(a, n) * 2 + lib_count("abcabc", 'a'); }
NOINLINE unsigned lib_mix_a(unsigned x) { x ^= x >> 13; x *= 0x5bd1e995u; x ^= x >> 15; return x * 7 + 3; }
NOINLINE unsigned lib_mix_b(unsigned x) { x ^= x >> 13; x *= 0x5bd1e995u; x ^= x >> 15; return x * 7 + 3; }
NOINLINE int lib_one(void) { return 1; }
#include <stddef.h>
/* Hidden: an executable's own `strnlen` would otherwise be in its dynamic symbols, a name. */
__attribute__((visibility("hidden"))) NOINLINE size_t strnlen(const char *s, size_t n) { size_t k = 0; while (k < n && s[k]) k += 1 + (lib_weights[s[k] & 7] > 9); return k; }
"#;

const MAIN_A: &str = r#"
#include <stdio.h>
int main(int argc, char **argv) {
    int a[4] = {argc, 2, 3, 4};
    printf("%d %d %ld %d %u %u %d\n", lib_sum(a, 4), lib_count(argv[0], '/'), lib_hash(argv[0]),
           lib_twice(a, argc), lib_mix_a(argc), lib_mix_b(argc + 1), lib_one());
    printf("%zu\n", strnlen(argv[0], argc + 8));
    return 0;
}
"#;

/// Another program: its own functions first (the library code lands elsewhere), other calls.
const MAIN_B: &str = r#"
#include <stdio.h>
__attribute__((noinline)) int own_scale(int x, int y) { return x * y + (x >> 2) - (y << 3); }
__attribute__((noinline)) int own_loop(const char *s) { int n = 0; for (; *s; s++) n += *s % 7; return n; }
/* Hands its arguments on to a recognised function: its parameters stay what its code proves. */
__attribute__((noinline)) size_t own_len(const char *s, size_t n) { return strnlen(s, n); }
int main(int argc, char **argv) {
    int a[3] = {argc, 5, 6};
    printf("%d %d %d %ld %d %u %u %d\n", own_scale(argc, 3), own_loop(argv[0]), lib_twice(a, 3),
           lib_hash("x"), lib_count("aaa", 'a') + lib_sum(a, 2), lib_mix_a(1), lib_mix_b(2), lib_one());
    printf("%zu\n", own_len(argv[0], argc + 3));
    return 0;
}
"#;

fn have_tools() -> bool {
    let ok = fd_testkit::cc::cc_available()
        && Command::new("ar").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipped: no host cc or ar");
    }
    ok
}

fn compile(source: &str, flags: &[&str]) -> PathBuf {
    fd_testkit::cc::compile_c(source, flags).unwrap_or_else(|e| panic!("{e}"))
}

/// The library as a static archive (only its symbol table is read).
fn archive(dir: &Path) -> PathBuf {
    let object = compile(LIB, &["-O2", "-c"]);
    let path = dir.join("liblib.a");
    let _ = std::fs::remove_file(&path);
    let status = Command::new("ar").arg("rcs").arg(&path).arg(&object).status().expect("ar");
    assert!(status.success());
    path
}

fn program(main: &str, flags: &[&str]) -> PathBuf {
    let source = format!("{LIB}\n{main}");
    compile(&source, flags)
}

fn open(path: &Path, libsig: LibsigOptions) -> Session {
    fd_pipeline::open(path, &Options { jobs: 2, libsig, ..Options::default() }).expect("open")
}

fn dir() -> PathBuf {
    let d = fd_testkit::cc::scratch_dir().join(format!("libsig.{}", std::process::id()));
    std::fs::create_dir_all(&d).expect("scratch");
    d
}

#[test]
fn build_merge_match() {
    if !have_tools() {
        return;
    }
    let work = dir();
    let lib = archive(&work);
    let a = program(MAIN_A, &["-O2"]);
    let b = program(MAIN_B, &["-O2", "-s"]);
    let off = LibsigOptions { off: true, ..LibsigOptions::default() };

    // Build from A with the archive's symbols, twice, and merge.
    let sa = open(&a, off.clone());
    let (mut built, stats) = fd_pipeline::libsig::build_from_symbols(
        &sa,
        std::slice::from_ref(&lib),
        false,
        "liblib",
        "gnu",
        "a test",
    )
    .expect("build");
    assert_eq!(stats.library_functions, 8, "{stats:?}");
    let bytes = built.write();
    let one = SigFile::parse(std::borrow::Cow::Owned(bytes.clone())).expect("parse");
    assert_eq!(one.meta.family, "gnu");
    let (mut merged, mstats) = merge(&[&one, &one]);
    assert_eq!(mstats.duplicates, one.entries().len());
    assert_eq!(merged.write(), bytes, "merging a file with itself gives the file");
    let file = work.join("lib.libsig");
    std::fs::write(&file, &bytes).expect("write");

    // Match in the stripped B.
    let on = LibsigOptions { files: vec![file.clone()], only_files: true, off: false };
    let sb = open(&b, on.clone());
    let names = sb.names();
    let mut named: Vec<String> = Vec::new();
    for f in sb.functions() {
        let n = names.function_name(f.id);
        if n.source == Some(NameSource::Library) {
            named.push(n.forms.map(|x| x.raw.to_string()).unwrap_or_default());
        }
    }
    named.sort();
    // The two look-alikes and the tiny function get no name; the caller is named by its calls.
    assert_eq!(named, vec!["lib_count", "lib_hash", "lib_sum", "lib_twice", "strnlen"], "{named:?}");
    let r = sb.libsig().expect("recognition ran");
    let twice =
        sb.functions().find(|f| r.name(f.id).is_some_and(|n| n.name == "lib_twice")).expect("lib_twice");
    assert!(matches!(
        r.name(twice.id).map(|n| n.evidence),
        Some(fd_pipeline::fd_libid::matcher::Evidence::Calls(_))
    ));

    // The header says where the name comes from; recognition off prints what no file prints.
    let id = sb.select(Selector::Name("lib_hash")).expect("select");
    let mut worker = sb.new_worker();
    let text = sb.decompile_one(id, &mut worker, &Default::default()).text.to_string();
    assert!(text.contains(" * name: lib_hash (library signature, likely: GNU liblib)"), "{text}");
    assert!(text.contains(" * library signature: code\n"), "{text}");
    let s_off = open(&b, off);
    let s_none = open(&b, LibsigOptions { files: vec![], only_files: true, off: false });
    assert!(s_none.libsig().is_none());
    let entry = sb.program().function(id).entry();
    let texts: Vec<String> = [&s_off, &s_none]
        .iter()
        .map(|s| {
            let id = s.select(Selector::Address(entry)).expect("select");
            let mut w = s.new_worker();
            s.decompile_one(id, &mut w, &Default::default()).text.to_string()
        })
        .collect();
    assert_eq!(texts[0], texts[1]);
    assert!(!texts[0].contains("library signature"));

    // A recognised name's prototype is no fact about its parameters: `strnlen`'s own list is its
    // code's, and a function that hands it its arguments keeps both of its parameters.
    let mut w = sb.new_worker();
    let id = sb.select(Selector::Name("strnlen")).expect("strnlen");
    let text = sb.decompile_one(id, &mut w, &Default::default()).text.to_string();
    assert!(text.contains(" * library prototype (fd-libdata, likely): size_t strnlen("), "{text}");
    assert!(text.contains("; its C types go to the calls"), "{text}");
    let signature = |s: &Session, entry| {
        let id = s.select(Selector::Address(entry)).expect("select");
        let mut w = s.new_worker();
        let t = s.decompile_one(id, &mut w, &Default::default()).text.to_string();
        t.lines().find(|l| l.starts_with(" *   signature:")).unwrap_or_default().replace("strnlen", "")
    };
    let callers: Vec<_> =
        sb.program().callers(id).iter().map(|e| sb.program().function(e.function()).entry()).collect();
    assert!(!callers.is_empty());
    for entry in callers {
        let (on, off) = (signature(&sb, entry), signature(&s_off, entry));
        assert_eq!(on, off);
        assert!(!on.is_empty());
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// On the corpus' small MSVC input: the shipped files name its runtime functions at the
/// precision bar; a file built from its own PDB names them all but the look-alikes, rightly.
#[test]
fn msvc_corpus_precision() {
    let corpus = fd_testkit::skip_without_corpus!();
    let dir = corpus.join("msvc/obs-studio-33.0.3");
    let (exe, pdb) = (dir.join("obs-browser-page.exe"), dir.join("obs-browser-page.pdb"));
    if !exe.is_file() || !pdb.is_file() {
        eprintln!("skipped: {} not in the corpus (scripts/corpus/fetch_msvc.py)", exe.display());
        return;
    }
    let off = LibsigOptions { off: true, ..LibsigOptions::default() };
    let session =
        fd_pipeline::open(&exe, &Options { jobs: 2, no_debug: true, libsig: off, ..Options::default() })
            .expect("open");
    let truth = fd_pipeline::libsig::truth(&session, &pdb).expect("truth");
    let mut messages = Vec::new();
    let eval = |r: &fd_pipeline::libsig::Recognition| {
        fd_pipeline::fd_libid::truth::evaluate(
            session.program(),
            &r.used_files(),
            &r.matches,
            &truth,
            r.sigs.as_ref(),
        )
    };
    if !fd_pipeline::fd_libid::shipped::FILES.is_empty() {
        let shipped = fd_pipeline::libsig::recognize_with(&session, &LibsigOptions::default(), &mut messages)
            .expect("a shipped file applies");
        let e = eval(&shipped);
        assert!(e.precision() >= 0.995, "{}", e.table());
        assert!(e.total().right >= 450, "{}", e.table());
    }
    let (mut own, _) =
        fd_pipeline::libsig::build_from_pdb(&session, &pdb, None, false, "test").expect("build");
    let file = dir_for_test().join("obsbp.libsig");
    std::fs::write(&file, own.write()).expect("write");
    let only = LibsigOptions { files: vec![file], only_files: true, off: false };
    let r =
        fd_pipeline::libsig::recognize_with(&session, &only, &mut messages).expect("its own file applies");
    let e = eval(&r);
    assert_eq!(e.total().wrong, 0, "{}", e.table());
    assert!(e.total().right >= 450, "{}", e.table());
}

fn dir_for_test() -> PathBuf {
    dir()
}
