//! Parameters passed on the stack print as what C passes there (EMIT.md, "The frame"): the
//! functions of `fixtures/stack_params.c` (nine parameters of mixed widths, a byte and an int read
//! of one slot, a parameter's address passed on and a parameter written, a structure passed by
//! value, two parameters copied by one 16-byte move, register parameters the function does not
//! read before its stack ones) are decompiled from System V builds (made
//! here with the host `cc`) and Win64 builds (committed, made with zig), at `-O2` and `-O0`; each
//! text is compiled with the host `gcc` against the prelude and run against the source compiled
//! natively, on the same arguments. Skipped with a notice without `cc`/`gcc`.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use fd_pipeline::{FuncOptions, Options, Selector, Session, State, VerifyOptions};

const SOURCE: &str = include_str!("fixtures/stack_params.c");

/// The functions, and how the driver calls the decompiled text: `$` stands for the arguments of
/// the source call; `{sysv}` / `{win64}` variants where the ABI changes the parameter list.
const CALLS: &[(&str, &str, &str)] = &[
    ("mix9", "a, b, c, d, e, f, g, h, i", "a, b, c, d, e, f, g, h, i"),
    ("parts9", "a, b, c, d, e, f, g, h, i", "a, b, c, d, e, f, g, h, i"),
    ("addr9", "a, b, c, d, e, f, g, h, i", "a, b, c, d, e, f, g, h, i"),
    // System V passes the structure in three stack words, Win64 a pointer to a copy.
    ("byval", "a, b, c, d, e, f, s.x, s.y, s.z, t", "a, b, c, d, e, f, &s, t"),
    ("copy9", "&pair, b, c, d, e, f, g, h, i", "&pair, b, c, d, e, f, g, h, i"),
    ("skip7", "a, b, c, d, e, f, g", "a, b, c, d, e, f, g"),
];

/// The other functions the texts call.
const CALLEES: &[&str] = &["bump", "pair_sum"];

fn gcc_available() -> bool {
    Command::new("gcc").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn text(session: &Session, name: &str) -> String {
    let id = session.select(Selector::Name(name)).expect("the function");
    let mut worker = session.new_worker();
    let options = FuncOptions { verify: Some(VerifyOptions::default()), ..FuncOptions::default() };
    let out = session.decompile_one(id, &mut worker, &options);
    assert_eq!(out.state, State::Ok, "{name}: {}", out.text);
    out.text.to_string()
}

/// Renames every function of the fixture in `text` (whole words) with `suffix`.
fn rename(text: &str, suffix: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let names: Vec<&str> = CALLS.iter().map(|c| c.0).chain(CALLEES.iter().copied()).collect();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let word = bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_';
        let start_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if word && start_ok {
            let end = (i..bytes.len())
                .find(|&j| !(bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_'))
                .unwrap_or(bytes.len());
            let w = &text[i..end];
            out.push_str(w);
            if names.contains(&w) {
                out.push_str(suffix);
            }
            i = end;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn gcc(dir: &Path, args: &[&str]) {
    let out = Command::new("gcc").current_dir(dir).args(args).output().unwrap();
    assert!(out.status.success(), "gcc {args:?}:\n{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn stack_parameters_compute_what_the_source_computes() {
    if !fd_testkit::cc::cc_available() || !gcc_available() {
        println!("no host cc or gcc: skipping");
        return;
    }
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let source_main = format!("{SOURCE}\nint main(void) {{ return 0; }}\n");
    let mut builds: Vec<(String, PathBuf, bool)> = Vec::new();
    for opt in ["-O2", "-O0"] {
        let path = fd_testkit::cc::compile_c(&source_main, &[opt, "-fno-pie", "-no-pie"])
            .expect("compile the fixture");
        builds.push((format!("elf{}", &opt[1..]), path, false));
    }
    for opt in ["O2", "O0"] {
        builds.push((format!("pe{opt}"), fixtures.join(format!("stack_params_{opt}.dll")), true));
    }
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("stack_params");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("fd_prelude.h"), fd_emit::PRELUDE).unwrap();
    std::fs::write(dir.join("source.c"), SOURCE).unwrap();
    let mut objects = vec!["source.c".to_string()];
    let mut main = String::from(
        "#include <stdio.h>\n#include <stdint.h>\ntypedef long long i64;\n\
         struct Three { i64 x, y, z; };\nstruct Pair { i64 lo, hi; } pair;\n",
    );
    let mut body = String::from(
        "int main(void) {\n    uint64_t seed = 0x9e3779b97f4a7c15ull; int failed = 0;\n\
         for (int round = 0; round < 200; round++) {\n",
    );
    for v in ["a", "b", "c", "d", "e", "f", "g", "h", "i"] {
        writeln!(body, "        seed = seed * 6364136223846793005ull + 1442695040888963407ull; i64 {v} = (i64)(seed >> 7) >> (round % 50);").unwrap();
    }
    body.push_str("        struct Three s = { a ^ 77, b - 5, c * 3 }; short t = (short)i;\n");
    for name in CALLS.iter().map(|c| c.0).chain(CALLEES.iter().copied()) {
        writeln!(main, "i64 {name}();").unwrap();
    }
    for (label, path, win64) in &builds {
        let session = fd_pipeline::open(path, &Options { jobs: 1, ..Options::default() }).expect("open");
        let suffix = format!("_{label}");
        let mut unit = String::from("#include \"fd_prelude.h\"\n");
        // Callees first: the texts declare nothing else.
        for name in CALLEES.iter().copied().chain(CALLS.iter().map(|c| c.0)) {
            unit.push_str(&rename(&text(&session, name), &suffix));
            unit.push('\n');
            writeln!(main, "uint64_t {name}{suffix}();").unwrap();
        }
        let file = format!("{label}.c");
        std::fs::write(dir.join(&file), unit).unwrap();
        objects.push(file);
        for &(name, sysv, w64) in CALLS {
            let args = if *win64 { w64 } else { sysv };
            let source_args = match name {
                "byval" => "a, b, c, d, e, f, s, t",
                "copy9" => "&pair, b, c, d, e, f, g, h, i",
                "skip7" => "a, b, c, d, e, f, g",
                _ => "a, b, c, d, e, f, g, h, i",
            };
            // The narrow parameters get the source's conversions on both sides.
            let source_call = format!("{name}({source_args})");
            writeln!(
                body,
                "        {{ i64 want = {source_call}, got = (i64){name}{suffix}({args});\n\
                 \x20         if (want != got) {{ printf(\"{label} {name} round %d: want %llx got %llx\\n\", round, want, got); failed = 1; }} }}"
            )
            .unwrap();
        }
    }
    body.push_str("    }\n    printf(failed ? \"FAILED\\n\" : \"ok\\n\");\n    return failed;\n}\n");
    main.push_str(&body);
    std::fs::write(dir.join("main.c"), main).unwrap();
    objects.push("main.c".to_string());
    let mut args =
        vec!["-std=gnu17", "-O1", "-w", "-fpermissive", "-fwrapv", "-fno-strict-aliasing", "-o", "run"];
    args.extend(objects.iter().map(String::as_str));
    gcc(&dir, &args);
    let out = Command::new("timeout").current_dir(&dir).args(["60", "./run"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && stdout.ends_with("ok\n"), "{stdout}\n(texts in {})", dir.display());
}
