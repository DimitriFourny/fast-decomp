//! Shared helpers of the integration tests: a shorthand for CFG-shaped functions in the text
//! IR, and a checked run of the structurer.

#![allow(dead_code)]

pub mod generate;

use std::fmt::Write;

use fd_ir::test_isa::ISA;
use fd_ir::{Cfg, DomTree, Function};
use fd_structure::{Metrics, Options, Regions, StructureScratch, dump, structure_with, verify_regions};

/// Expands a CFG shorthand into the text IR and parses it. One block per line:
///
/// ```text
/// b0: if b1 b2                      a block that only tests (pure condition)
/// b1: S; if b2 b3                   `S;` adds a store, which makes the block impure
/// b5: P; ret                        `P;` adds a pure computation (a tail copies only those)
/// b2: jump b3
/// b3: switch 0:b1 1:b2 default:b4
/// b4: ret                           also: trap, unreachable, ijump, tailcall
/// ```
///
/// Every condition compares the function's first argument with a different constant.
pub fn cfg_ir(spec: &str) -> Function {
    let mut text = String::from("func @0x1000 isa=test form=ssa {\n");
    let mut next_value = 1;
    for (index, line) in spec.lines().map(str::trim).filter(|l| !l.is_empty()).enumerate() {
        let (name, mut rest) = line.split_once(':').expect("block name");
        writeln!(text, "{}:", name.trim()).unwrap();
        if index == 0 {
            text.push_str("  v0:64 = entryreg r1\n");
        }
        rest = rest.trim();
        loop {
            if let Some(tail) = rest.strip_prefix("S;") {
                text.push_str("  store v0, v0\n");
                rest = tail.trim();
            } else if let Some(tail) = rest.strip_prefix("P;") {
                writeln!(text, "  v{next_value}:64 = add v0, v0").unwrap();
                next_value += 1;
                rest = tail.trim();
            } else {
                break;
            }
        }
        let words: Vec<&str> = rest.split_whitespace().collect();
        match words.as_slice() {
            ["if", taken, not_taken] => {
                let (k, c) = (next_value, next_value + 1);
                next_value += 2;
                writeln!(
                    text,
                    "  v{k}:64 = const {k}\n  v{c}:1 = eq v0, v{k}\n  branch v{c}, {taken}, {not_taken}"
                )
                .unwrap();
            }
            ["jump", target] => writeln!(text, "  jump {target}").unwrap(),
            ["switch", cases @ ..] => {
                let cases: Vec<String> = cases.iter().map(|case| case.replace(':', " => ")).collect();
                writeln!(text, "  switch v0, {}", cases.join(", ")).unwrap();
            }
            ["ret"] => text.push_str("  return []\n"),
            ["trap"] => text.push_str("  trap.ud\n"),
            ["unreachable"] => text.push_str("  unreachable\n"),
            ["ijump"] => text.push_str("  ijump v0 []\n"),
            ["tailcall"] => text.push_str("  tailcall v0 []\n"),
            other => panic!("bad terminator {other:?}"),
        }
    }
    text.push_str("}\n");
    parse(&text)
}

pub fn parse(text: &str) -> Function {
    let func = fd_ir::parse(text, &ISA).unwrap_or_else(|e| panic!("{e}\n{text}"));
    if let Err(violations) = fd_ir::verify(&func) {
        panic!("{violations:?}\n{text}");
    }
    func
}

pub struct Structured {
    pub regions: Regions,
    pub metrics: Metrics,
    pub text: String,
}

/// Structures `func` with `options` and checks the result with `verify_regions`.
pub fn structure_checked(func: &Function, options: &Options) -> Structured {
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    cfg.compute(func);
    dom.compute(func, &cfg);
    let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());
    structure_with(func, &cfg, &dom, options, &mut regions, &mut scratch);
    let text = dump(func, &regions);
    if let Err(error) = verify_regions(func, &cfg, &regions) {
        let mut ir = String::new();
        fd_ir::print(func, &mut ir);
        panic!("{error}\n{ir}\n{text}");
    }
    let metrics = Metrics::of(func, &regions);
    Structured { regions, metrics, text }
}

/// Structures `spec` (see [`cfg_ir`]) with the default options, and also in every degraded mode
/// (flat fallback, no short-circuit, shallow nesting), each checked by `verify_regions`.
pub fn structure_spec(spec: &str) -> Structured {
    let func = cfg_ir(spec);
    structure_all_modes(&func)
}

pub fn structure_all_modes(func: &Function) -> Structured {
    let flat = structure_checked(func, &Options { max_blocks: 0, ..Options::DEFAULT });
    assert!(flat.regions.is_flat());
    structure_checked(func, &Options { short_circuit: false, ..Options::DEFAULT });
    for max_depth in 0..3 {
        let shallow = structure_checked(func, &Options { max_depth, ..Options::DEFAULT });
        assert!(shallow.metrics.max_depth <= max_depth, "{}", shallow.text);
    }
    structure_checked(func, &Options::DEFAULT)
}
