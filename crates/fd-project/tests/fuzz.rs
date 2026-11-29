//! Malformed and adversarial projects (docs/reference/PROJECT.md, "Robustness"): mutated records and
//! declarations, deep nesting, huge numbers and sizes, recursive structures, colliding names.
//! Reading never panics, stays bounded, and every finding is located in its file.

use std::path::PathBuf;
use std::time::Instant;

use fd_project::ctype::Abi;
use fd_project::{Meta, Project};

const TYPES: &str = "\
typedef struct Player Player;
enum Mode { IDLE, RUN = 4, STOP };
enum Mask @flags : uint8_t { A = 1, B = 2, C = 1 << 2 };
struct Vec3 { float x, y, z; };
struct Player @size(0x60) {
    int32_t id;
    struct Vec3 pos @ 0x8;
    enum Mode mode;
    Player *next @ 0x20;
    union { uint32_t bits; float f; } @ 0x28;
    char name[16] @ 0x30;
    void (*on_hit)(Player *self, int32_t damage) @ 0x40;
    struct Item { int16_t count; } items[];
};
";

const RECORDS: &str = r#"{"func":"0x1000","name":"Player::take_damage","sig":"int32_t take_damage(struct Player *this, int32_t amount, const char *source)"}
{"line":"0x1004","comment":"the armor is applied first"}
{"global":"0x4000","name":"g_players","type":"struct Player *"}
{"local":{"func":"0x1000","param":2},"name":"amount","type":"int32_t"}
{"local":{"func":"0x1000","frame":"-0x18"},"name":"buffer"}
{"field":{"struct":"Player","offset":"0x50"},"name":"armor","type":"enum Mask"}
{"field":{"struct":"Enemy","offset":"0x10"},"name":"hp","type":"int32_t","comment":"known from one access"}
{"func":"0x1000","comment":"x","delete":true}
"#;

fn meta() -> Meta {
    Meta {
        format: fd_project::FORMAT,
        binary: "game.exe".into(),
        size: 1,
        sha256: "00".repeat(32),
        quick_hash: "0000000000000000".into(),
        created_by: "test".into(),
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// One random edit of `text`: a byte flipped, a span deleted, duplicated or replaced by a token
/// that matters to the readers.
fn mutate(text: &str, rng: &mut Rng) -> String {
    const TOKENS: &[&str] = &[
        "{",
        "}",
        "[",
        "]",
        "\"",
        ",",
        ":",
        "@",
        "@size(",
        "0xffffffffffffffffffff",
        "-0x80000000",
        "999999999999",
        "struct ",
        "union ",
        "enum ",
        "typedef ",
        "*",
        "(*",
        ")",
        "[4294967295]",
        "\\u",
        "\\ud800",
        "\u{0}",
        "null",
        "true",
        "\"delete\":true,",
        "\"noreturn\":1,",
        "/*",
        "#define X",
        "struct Player p;",
        "::",
        "operator",
        "~",
        "1 << 63",
        "sizeof(struct Player)",
    ];
    let mut bytes = text.as_bytes().to_vec();
    if bytes.is_empty() {
        bytes.push(b'x');
    }
    let at = rng.below(bytes.len());
    match rng.below(5) {
        0 => bytes[at] ^= 1 << rng.below(8),
        1 => {
            let end = (at + rng.below(16)).min(bytes.len());
            bytes.drain(at..end);
        }
        2 => {
            let end = (at + rng.below(32)).min(bytes.len());
            let copy: Vec<u8> = bytes[at..end].to_vec();
            bytes.splice(at..at, copy);
        }
        _ => {
            let token = TOKENS[rng.below(TOKENS.len())];
            bytes.splice(at..at, token.bytes());
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn check(types: &str, records: &str) {
    let p = Project::from_texts(PathBuf::from("."), meta(), Abi::SysV, types, records);
    let lines = |t: &str| t.lines().count() as u32 + 1;
    for problem in &p.problems {
        let max = match problem.file {
            fd_project::TYPES_FILE => lines(types),
            _ => lines(records),
        };
        assert!(problem.line <= max, "{problem} beyond the file ({max} lines)");
        assert!(!problem.message.is_empty());
    }
    // What reads back from the state reads back the same.
    let compact = p.compacted();
    let again = Project::from_texts(PathBuf::from("."), meta(), Abi::SysV, types, &compact);
    assert_eq!(again.compacted(), compact);
}

#[test]
fn the_clean_project_reads_without_errors() {
    let p = Project::from_texts(PathBuf::from("."), meta(), Abi::SysV, TYPES, RECORDS);
    let errors: Vec<_> = p.errors().collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(p.state.len(), 13);
}

#[test]
fn mutated_projects_are_read_without_panic() {
    let clock = Instant::now();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for round in 0..3000 {
        let mut types = TYPES.to_string();
        let mut records = RECORDS.to_string();
        for _ in 0..1 + round % 4 {
            if rng.below(2) == 0 {
                types = mutate(&types, &mut rng);
            } else {
                records = mutate(&records, &mut rng);
            }
        }
        check(&types, &records);
    }
    eprintln!("3000 mutants in {:.2} s", clock.elapsed().as_secs_f64());
}

#[test]
fn adversarial_shapes_are_bounded() {
    let deep_json = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let deep_c = format!("struct D {{ {} int x; {} }};", "struct {".repeat(5000), "};".repeat(5000));
    let deep_type = format!("typedef int {}t{};", "(*".repeat(10_000), ")".repeat(10_000));
    let huge = "struct H @size(0xffffffff) { char a[0xffffffff]; char b[2]; };\nstruct I { char a[4000000000]; char b[4000000000]; };\n";
    let many_fields: String = (0..20_000)
        .map(|k| format!("{{\"field\":{{\"struct\":\"S{}\",\"offset\":\"{:#x}\"}},\"name\":\"f{k}\",\"type\":\"int32_t\"}}\n", k % 7, k * 2))
        .collect();
    let recursive = "struct A { struct B b; }; struct B { struct A a; }; struct C { struct C *self; struct C again[2]; };";
    let colliding: String = (0..2000)
        .map(|k| {
            format!(
                "{{\"func\":\"{:#x}\",\"name\":\"same\"}}\n{{\"global\":\"{:#x}\",\"name\":\"v{k}\"}}\n",
                0x1000 + k,
                k
            )
        })
        .collect();
    let arrays =
        "struct Big { char m[0x10000][0x10000]; }; struct Wide { struct Vec { double v[256]; } rows[256]; };";
    let enum_overflow = "enum E { A = 0xffffffffffffffff, B, C = -0x8000000000000001 };";
    for (types, records) in [
        ("", deep_json.as_str()),
        (deep_c.as_str(), ""),
        (deep_type.as_str(), ""),
        (huge, ""),
        ("struct S0 @size(8) { int32_t a; };", many_fields.as_str()),
        (recursive, ""),
        ("", colliding.as_str()),
        (arrays, ""),
        (enum_overflow, ""),
    ] {
        let clock = Instant::now();
        check(types, records);
        // A bound against blow-up, not a speed test: it has to hold in a debug build on a
        // loaded machine (it failed at 10 s with three other builds running).
        assert!(clock.elapsed().as_secs_f64() < 60.0, "too slow");
    }
    // Leaves stay bounded on a structure of 65,536 elements.
    let p = Project::from_texts(PathBuf::from("."), meta(), Abi::SysV, arrays, "");
    for (r, _) in p.types.records.iter().enumerate() {
        let leaves = fd_project::ctype::layout::leaves(&p.types, fd_project::ctype::RecordId(r as u32));
        assert!(leaves.len() <= fd_project::ctype::layout::MAX_LEAVES);
    }
}
