//! Types change only declarations and the spelling of conversions (TYPES.md, validity): the
//! functions of `types_fixture.c` are decompiled with the type stage and without it, both texts
//! are compiled with the host `gcc` against the prelude, and both are run on the same memory
//! (an arena whose 8-byte words are null or pointers into the arena): return
//! values and the arena afterwards must be equal. Skipped with a notice without `cc`/`gcc`.

use std::fmt::Write;
use std::path::PathBuf;
use std::process::Command;

use fd_pipeline::{FuncOptions, Options, Selector, Session};

/// The functions and their arguments: `p` a pointer into the arena, `n` a small count.
const FUNCTIONS: &[(&str, &str)] = &[
    ("sum_list", "pn"),
    ("bump", "pn"),
    ("pair_mix", "pn"),
    ("pairs_sum", "pn"),
    ("chain", "p"),
    ("find_key", "pnn"),
    ("bytes", "p"),
    ("link_after", "pp"),
];

fn session(no_types: bool) -> Option<Session> {
    if !fd_testkit::cc::cc_available() {
        return None;
    }
    let path =
        fd_testkit::cc::compile_c(include_str!("types_fixture.c"), &["-O2"]).expect("compile the fixture");
    Some(fd_pipeline::open(path, &Options { jobs: 1, no_types, ..Options::default() }).expect("open"))
}

fn text(session: &Session, name: &str) -> String {
    let id = session.select(Selector::Name(name)).expect("the function");
    let mut worker = session.new_worker();
    session.decompile_one(id, &mut worker, &FuncOptions::default()).text.to_string()
}

#[test]
fn typed_and_untyped_texts_compute_the_same() {
    let (Some(typed), Some(untyped)) = (session(false), session(true)) else {
        println!("no host cc: skipping");
        return;
    };
    if !Command::new("gcc").arg("--version").output().is_ok_and(|o| o.status.success()) {
        println!("no gcc: skipping");
        return;
    }
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("types_compare");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("fd_prelude.h"), fd_emit::PRELUDE).unwrap();
    let mut files = Vec::new();
    let mut structured = 0;
    for &(name, _) in FUNCTIONS {
        for (version, session) in [("t", &typed), ("u", &untyped)] {
            let body = text(session, name);
            if version == "t" && body.contains("->") {
                structured += 1;
            }
            if version == "u" {
                assert!(!body.contains("struct s_"), "{body}");
            }
            // One translation unit per function: each declares its own view of a structure.
            let renamed = body
                .replace(&format!(" {name}("), &format!(" {name}_{version}("))
                .replace(&format!("*{name}("), &format!("*{name}_{version}("));
            let file = format!("{name}_{version}.c");
            std::fs::write(dir.join(&file), format!("#include \"fd_prelude.h\"\n{renamed}\n")).unwrap();
            files.push(file);
        }
    }
    assert!(structured >= 4, "the typed texts use fields in {structured} functions");
    // `p->w = p->w * 2 + p->key`: the double field is read and written as a double.
    let bump = text(&typed, "bump");
    assert!(bump.contains("double f0x20_f64;") && bump.contains("->f0x20_f64 = "), "{bump}");
    // The driver: every function, both versions, on the same arenas.
    let mut main = String::from(
        "#include <stdio.h>\n#include <string.h>\n#include <stdint.h>\n\
         typedef uint64_t (*fn2)();\n",
    );
    for (name, _) in FUNCTIONS {
        writeln!(main, "extern char {name}_t[], {name}_u[];").unwrap();
    }
    main.push_str(
        "#define WORDS 512\nstatic uint64_t arena[WORDS], pristine[WORDS], after_t[WORDS];\n\
         static uint64_t rnd = 88172645463325252ull;\n\
         static uint64_t next(void) { rnd ^= rnd << 13; rnd ^= rnd >> 7; rnd ^= rnd << 17; return rnd; }\n\
         static void fill(void) { for (int i = 0; i < WORDS; i++) { uint64_t r = next();\n\
           pristine[i] = r % 4 == 0 ? 0 : (uint64_t)&arena[(r >> 8) % (WORDS - 64)]; } }\n\
         int main(void) {\n  int bad = 0;\n  for (int round = 0; round < 64; round++) {\n    fill();\n\
           uint64_t a = (uint64_t)&arena[next() % (WORDS - 64)], b = (uint64_t)&arena[next() % (WORDS - 64)];\n\
           uint64_t n = next() % 9;\n",
    );
    for &(name, spec) in FUNCTIONS {
        let mut pointers = ["a", "b"].into_iter();
        let args: Vec<&str> =
            spec.chars().map(|c| if c == 'p' { pointers.next().unwrap_or("a") } else { "n" }).collect();
        let args = args.join(", ");
        writeln!(
            main,
            "    memcpy(arena, pristine, sizeof arena); uint64_t rt_{name} = ((fn2)(void *){name}_t)({args}); \
             memcpy(after_t, arena, sizeof arena);\n    memcpy(arena, pristine, sizeof arena); \
             uint64_t ru_{name} = ((fn2)(void *){name}_u)({args});\n    if (rt_{name} != ru_{name} || memcmp(after_t, arena, sizeof arena)) \
             {{ printf(\"{name} differs in round %d\\n\", round); bad = 1; }}"
        )
        .unwrap();
    }
    main.push_str("  }\n  return bad;\n}\n");
    std::fs::write(dir.join("main.c"), main).unwrap();
    let mut args: Vec<String> =
        ["-std=gnu17", "-O1", "-fwrapv", "-fno-strict-aliasing", "-w", "-o", "run", "main.c"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    args.extend(files);
    let out = Command::new("gcc").current_dir(&dir).args(&args).output().unwrap();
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
