//! C++ classes in the text (CLASSES.md part 2), on `classes_fixture.cpp` built with the host
//! `c++` with and without RTTI: the class layouts of `types.h` compile, methods take `this` of
//! their class, virtual calls print through the class (or generically), constructors install
//! vtables through `this->vt`; and the typed texts compute what the untyped ones do (compiled
//! with `gcc` against the prelude and the declarations, run on objects built in memory whose
//! vtables point to recording functions). Skipped with a notice without `c++`/`gcc`.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use fd_pipeline::{MemorySink, Options, RunOptions, Selector, Session};

/// Functions compared, their arguments (`p` an object of the arena, `n` a small number).
const FUNCTIONS: &[(&str, &str)] = &[
    ("Base__get", "pn"),
    ("Base__put", "pn"),
    ("Derived__get", "pn"),
    ("Derived__put", "pn"),
    ("Multi__other", "pn"),
    ("Leaf__get", "pn"),
    ("call_get", "pn"),
    ("call_other", "pn"),
];

const FLAGS: &[&str] = &["-O2", "-fno-devirtualize", "-fno-devirtualize-speculatively"];

fn tools() -> bool {
    fd_testkit::cc::cxx_available()
        && Command::new("gcc").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn fixture(rtti: bool) -> PathBuf {
    let mut flags = FLAGS.to_vec();
    if !rtti {
        flags.push("-fno-rtti");
    }
    fd_testkit::cc::compile_cxx(include_str!("classes_fixture.cpp"), &flags).expect("compile the fixture")
}

/// Every function's text and the declarations, as a single-file export has them.
fn run(path: &Path, no_types: bool, jobs: usize) -> (Session, MemorySink) {
    let session = fd_pipeline::open(path, &Options { jobs, no_types, ..Options::default() }).expect("open");
    let mut sink = MemorySink::like_single_file();
    session.run(&RunOptions::default(), &mut sink).expect("run");
    (session, sink)
}

fn text<'s>(session: &Session, sink: &'s MemorySink, name: &str) -> &'s str {
    let id = session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    sink.text(id).expect("a text")
}

/// The text with its definition renamed `<name>_<suffix>` (calls of it keep their name).
fn renamed(body: &str, name: &str, suffix: &str) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        let definition = lines.get(i + 1) == Some(&"{") && line.contains(&format!("{name}("));
        if definition {
            out.push_str(&line.replacen(&format!("{name}("), &format!("{name}_{suffix}("), 1));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

#[test]
fn class_texts_have_classes_and_virtual_calls() {
    if !tools() {
        println!("no c++/gcc: skipping");
        return;
    }
    for rtti in [true, false] {
        let path = fixture(rtti);
        let (session, sink) = run(&path, false, 2);
        let types = sink.declarations();
        // A derived class contains its base's members; the secondary base is a member.
        assert!(types.contains("#define FD_FIELDS_Derived FD_FIELDS_Base"), "{types}");
        assert!(types.contains("struct Derived { struct Derived_vtbl *vt; FD_FIELDS_Derived }"), "{types}");
        // (Without RTTI the class model infers `Derived : Base` from the constructors, not
        // Multi's second base: CLASSES.md section 5.)
        assert!(!rtti || types.contains("struct Other Other_base;"), "{types}");
        assert!(types.contains("FD_SLOTS_Derived FD_SLOTS_Base"), "{types}");
        let put = text(&session, &sink, "Derived__put");
        assert!(put.contains("(struct Derived *this, "), "{put}");
        // A function's own text names the class and the fields it uses (types.h has the layout).
        let id = session.select(Selector::Name("Derived__put")).unwrap();
        let alone =
            session.decompile_one(id, &mut session.new_worker(), &Default::default()).text.to_string();
        assert!(
            alone
                .contains("struct Derived; /* likely: a class, its layout is in types.h; fields used here: "),
            "{alone}"
        );
        // `this->get(v)`: its vtable pointer is read before a store, into a variable.
        assert!(put.contains("((struct Derived_vtbl *)v") && put.contains("->vf2_get(this"), "{put}");
        let get = text(&session, &sink, "Base__get");
        assert!(get.contains("struct Base *this") && get.contains("this->f0x8_64"), "{get}");
        let ctor = text(&session, &sink, "Derived__Derived");
        assert!(ctor.contains("this->vt = (void *)&vtable_Derived;"), "{ctor}");
        // Through a base pointer: the objects `main` passes are a `Multi` or a `Derived`, so
        // the class flow (CLASSES.md part 2) gives the parameter the class `Derived` (without
        // RTTI the model does not know `Multi : Derived`: no class). Through a secondary base:
        // no class known, the receiver is the first argument.
        let call = text(&session, &sink, "call_get");
        if rtti {
            assert!(call.contains("(struct Derived *a1") && call.contains("a1->vt->vf2_get(a1"), "{call}");
        } else {
            assert!(call.contains("(a1, 2)(a1") || call.contains("->vf2_get(a1"), "{call}");
        }
        let other = text(&session, &sink, "call_other");
        assert!(other.contains("VCALL("), "{other}");
        // The layouts compile: packed, padded, sizes asserted.
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("classes_h_{rtti}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fd_prelude.h"), fd_emit::PRELUDE).unwrap();
        std::fs::write(dir.join("types.c"), format!("#include \"fd_prelude.h\"\n{types}\n")).unwrap();
        let out = Command::new("gcc")
            .current_dir(&dir)
            .args(["-std=gnu17", "-fsyntax-only", "-Wall", "-Werror", "types.c"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn class_texts_are_the_same_for_any_thread_count() {
    if !tools() {
        println!("no c++/gcc: skipping");
        return;
    }
    let path = fixture(true);
    let (_, one) = run(&path, false, 1);
    let (_, four) = run(&path, false, 4);
    assert_eq!(one.concatenated(), four.concatenated());
    assert_eq!(one.declarations(), four.declarations());
}

#[test]
fn typed_and_untyped_class_texts_compute_the_same() {
    if !tools() {
        println!("no c++/gcc: skipping");
        return;
    }
    for rtti in [true, false] {
        let path = fixture(rtti);
        let (typed, typed_sink) = run(&path, false, 2);
        let (untyped, untyped_sink) = run(&path, true, 2);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("classes_run_{rtti}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fd_prelude.h"), fd_emit::PRELUDE).unwrap();
        let mut t = format!("#include \"fd_prelude.h\"\n{}\n", typed_sink.declarations());
        let mut u = String::from("#include \"fd_prelude.h\"\n");
        for &(name, _) in FUNCTIONS {
            t.push_str(&renamed(text(&typed, &typed_sink, name), name, "t"));
            let body = text(&untyped, &untyped_sink, name);
            assert!(!body.contains("struct "), "{body}");
            u.push_str(&renamed(body, name, "u"));
        }
        std::fs::write(dir.join("typed.c"), t).unwrap();
        std::fs::write(dir.join("untyped.c"), u).unwrap();
        std::fs::write(dir.join("main.c"), driver()).unwrap();
        let out = Command::new("gcc")
            .current_dir(&dir)
            .args(["-std=gnu17", "-O1", "-fwrapv", "-fno-strict-aliasing", "-w", "-o", "run"])
            .args(["main.c", "typed.c", "untyped.c"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "gcc rejected the texts in {}:\n{}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new("timeout").current_dir(&dir).args(["60", "./run"]).output().unwrap();
        assert!(
            run.status.success(),
            "{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

/// The driver: an arena of words (null, small numbers or pointers into the arena) in which the
/// objects' vtable pointers (offsets 0 and 40) point to a table of recording functions; each
/// function, typed and untyped, on the same arena; results, arena and the log of virtual calls
/// (slot and receiver) must be equal.
fn driver() -> String {
    let mut main = String::from(
        "#include <stdio.h>\n#include <string.h>\n#include <stdint.h>\n\
         typedef uint64_t (*fn2)();\n\
         static uint64_t log_[4096]; static int logged;\n\
         #include <stdlib.h>\n_Noreturn void __fdp_trap(const char *kind) { (void)kind; exit(3); }\n",
    );
    for k in 0..8 {
        writeln!(
            main,
            "static uint64_t rec{k}(uint64_t a) {{ if (logged < 4094) {{ log_[logged++] = {k}; log_[logged++] = a; }} return a * 31 + {k}; }}"
        )
        .unwrap();
    }
    main.push_str("static uint64_t vt[8] = {");
    for k in 0..8 {
        write!(main, "{}(uint64_t)rec{k}", if k > 0 { ", " } else { "" }).unwrap();
    }
    main.push_str("};\n");
    for (name, _) in FUNCTIONS {
        writeln!(main, "extern char {name}_t[], {name}_u[];").unwrap();
    }
    main.push_str(
        "#define WORDS 512\nstatic uint64_t arena[WORDS], pristine[WORDS], after_t[WORDS], log_t[4096];\n\
         static uint64_t rnd = 88172645463325252ull;\n\
         static uint64_t next(void) { rnd ^= rnd << 13; rnd ^= rnd >> 7; rnd ^= rnd << 17; return rnd; }\n\
         static void fill(void) { for (int i = 0; i < WORDS; i++) { uint64_t r = next();\n\
           pristine[i] = r % 4 == 0 ? r % 64 : (uint64_t)&arena[(r >> 8) % (WORDS - 64)]; }\n\
           for (int i = 0; i < WORDS - 8; i += 8) { pristine[i] = (uint64_t)vt; pristine[i + 5] = (uint64_t)vt; } }\n\
         int main(void) {\n  int bad = 0;\n  for (int round = 0; round < 64; round++) {\n    fill();\n\
           uint64_t a = (uint64_t)&arena[8 * (next() % (WORDS / 8 - 8))];\n\
           uint64_t n = next() % 9;\n    int lt;\n",
    );
    for &(name, spec) in FUNCTIONS {
        let args: Vec<&str> = spec.chars().map(|c| if c == 'p' { "a" } else { "n" }).collect();
        let args = args.join(", ");
        writeln!(
            main,
            "    memcpy(arena, pristine, sizeof arena); logged = 0;\n    uint64_t rt_{name} = ((fn2)(void *){name}_t)({args});\n\
             memcpy(after_t, arena, sizeof arena); memcpy(log_t, log_, sizeof log_); lt = logged;\n\
             memcpy(arena, pristine, sizeof arena); logged = 0;\n    uint64_t ru_{name} = ((fn2)(void *){name}_u)({args});\n\
             if (rt_{name} != ru_{name} || memcmp(after_t, arena, sizeof arena) || lt != logged || memcmp(log_t, log_, sizeof(uint64_t) * logged))\n\
             {{ printf(\"{name} differs in round %d\\n\", round); bad = 1; }}"
        )
        .unwrap();
    }
    main.push_str("  }\n  return bad;\n}\n");
    main
}
