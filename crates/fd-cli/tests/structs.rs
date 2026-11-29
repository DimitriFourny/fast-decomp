//! Groups of functions by the structure of their first parameter (TYPES.md section 3b) through
//! the command line: `structs.tsv`, the header line, the same line in a session, and a
//! project's anchor on one function of a group naming the structure in the others.

use std::path::{Path, PathBuf};
use std::process::Command;

#[track_caller]
fn ok_in(dir: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fast-decomp"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run fast-decomp");
    assert!(
        output.status.success(),
        "{args:?} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn fixture(name: &str) -> Option<(PathBuf, String)> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    let dir = fd_testkit::cc::scratch_dir().join("fd-cli-structs").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let built =
        fd_testkit::cc::compile_c(include_str!("structs_fixture.c"), &["-O2"]).expect("compile the fixture");
    std::fs::copy(&built, dir.join("prog")).expect("copy the fixture");
    Some((dir, "prog".to_string()))
}

/// The text of the function `name` in the export at `dir/out`.
fn function_text(dir: &Path, out: &str, name: &str) -> String {
    let index = std::fs::read_to_string(dir.join(out).join("index.tsv")).expect("index.tsv");
    let file = index
        .lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .find(|r| r.get(2) == Some(&name))
        .and_then(|r| r.get(4).map(|f| f.to_string()))
        .unwrap_or_else(|| panic!("{name} is not in the index"));
    std::fs::read_to_string(dir.join(out).join(file)).expect("function file")
}

#[test]
fn functions_of_one_member_object_are_a_group() {
    let Some((dir, binary)) = fixture("group") else { return };
    ok_in(&dir, &["export", &binary, "--out", "out", "--no-project"]);
    let index = std::fs::read_to_string(dir.join("out/structs.tsv")).expect("structs.tsv");
    let rows: Vec<Vec<&str>> = index.lines().skip(1).map(|l| l.split('\t').collect()).collect();
    assert_eq!(index.lines().next(), Some("group\tstructure\tfunctions\taddress\tname\tmember_by\trole"));
    let row = |name: &str| rows.iter().find(|r| r[4] == name).unwrap_or_else(|| panic!("{name}: {index}"));
    let (init, bump, peek) = (row("in_init"), row("in_bump"), row("in_peek"));
    assert_eq!((init[0], init[2]), (bump[0], "3"), "{index}");
    assert_eq!(peek[0], init[0], "{index}");
    assert_eq!((init[5], init[6]), ("parameter", "constructor-like"), "{index}");
    assert_eq!((bump[5], bump[6]), ("parameter", "-"), "{index}");
    // `in_peek` reads one word at offset 0: no structure of its own, its caller passes the object.
    assert_eq!(peek[5], "callers", "{index}");
    assert!(rows.iter().all(|r| r[4] != "out_run"), "a group of one is not listed: {index}");

    let line =
        format!(" * structure group: {} (likely: the first parameter of 3 functions, structs.tsv", init[0]);
    let text = function_text(&dir, "out", "in_bump");
    assert!(text.contains(&format!("{line})\n")), "{text}");
    let text = function_text(&dir, "out", "in_init");
    assert!(
        text.contains(&format!(
            "{line}; constructor-like: it only stores to the structure and returns it)\n"
        )),
        "{text}"
    );
    let text = function_text(&dir, "out", "in_peek");
    assert!(text.contains(&format!("{line}; of this one by the objects its callers pass)\n")), "{text}");
    // The structure's name is one `types.h` declares.
    let types = std::fs::read_to_string(dir.join("out/types.h")).expect("types.h");
    let name = init[0].strip_prefix("struct ").expect("a structure");
    assert!(
        types.contains(&format!("struct {name} {{")) || types.contains(&format!("#define {name} ")),
        "{types}"
    );
}

/// An anchor on one function of the group names the structure in the others: `in_bump` shares
/// no field with `in_init`, only the member object their caller passes.
#[test]
fn an_anchor_on_one_function_names_the_group() {
    let Some((dir, binary)) = fixture("anchor") else { return };
    ok_in(&dir, &["project", "init", &binary]);
    ok_in(
        &dir,
        &[
            "annotate",
            &binary,
            "types",
            "--decl",
            "struct In { int64_t a; int64_t b @ 0x8; int64_t c @ 0x10; };",
        ],
    );
    ok_in(&dir, &["export", &binary, "--out", "plain", "--no-project"]);
    let index = std::fs::read_to_string(dir.join("plain/index.tsv")).expect("index.tsv");
    let address = index
        .lines()
        .find(|l| l.split('\t').nth(2) == Some("in_init"))
        .and_then(|l| l.split('\t').next())
        .expect("in_init in the index")
        .to_string();
    ok_in(&dir, &["annotate", &binary, "func", &address, "--sig", "struct In *in_init(struct In *p)"]);
    ok_in(&dir, &["export", &binary, "--out", "out"]);
    let text = function_text(&dir, "out", "in_bump");
    assert!(text.contains("in_bump(struct In *"), "{text}");
    assert!(text.contains("->b"), "{text}");
}
