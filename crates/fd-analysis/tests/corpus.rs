//! Every function of the small corpus binaries and of `lua-gcc-O2` (with `FD_CORPUS`): discovery,
//! lifting, `optimize`, `analyze`; the result verifies and agrees with the optimized function under
//! the frame-aware checker. Skipped with a notice when `FD_CORPUS` is unset.

use std::collections::HashSet;

use fd_analysis::check::{FrameCheckOptions, FrameChecker};
use fd_analysis::stack::{CanaryFacts, CanarySource, EscapeRule, StackContext};
use fd_analysis::{AnalysisScratch, Context, Facts, analyze};
use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_discover::{Options, discover};
use fd_image::{Abi, Image};
use fd_ir::{Function, verify};
use fd_opt::{OptScratch, optimize};

fn check_binary(path: &str, rule: EscapeRule) -> (u32, u32) {
    let image = Image::open(path).unwrap_or_else(|e| panic!("{path}: {e:?}"));
    let lib = fd_libdata::Library::for_abi(if image.abi() == Abi::Win64 {
        fd_libdata::Abi::Win64
    } else {
        fd_libdata::Abi::SysV
    });
    let noreturn_import = |name: &str, library: Option<&str>| lib.is_noreturn(name, library);
    let options = Options { noreturn_import: &noreturn_import, ..Options::default() };
    let program = discover(&image, &options).unwrap_or_else(|e| panic!("{path}: {e:?}"));
    let abi = if image.abi() == Abi::Win64 { &fd_x86::WIN64 } else { &fd_x86::SYSV };
    let mut checks = HashSet::new();
    for (stub, import) in image.import_stubs() {
        if import.name == "__stack_chk_fail" {
            checks.insert(Va(stub));
        }
    }
    let is_check = |va: Va| checks.contains(&va);
    let sources = [CanarySource::Tls { base: fd_x86::regs::FS_BASE, offset: 0x28 }];
    let sources: &[CanarySource] = if image.abi() == Abi::SysV { &sources } else { &[] };
    let ctx = Context {
        stack: StackContext {
            canary: CanaryFacts { sources, is_check: Some(&is_check) },
            escape_rule: rule,
            callees: None,
        },
        interface: Default::default(),
        types: Default::default(),
    };
    let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
    let (mut builder, mut graph) = (FuncGraphBuilder::new(), FuncGraph::new());
    let (mut func, mut optimized) = (Function::new(&fd_x86::ISA), Function::new(&fd_x86::ISA));
    let mut lift = fd_x86::LiftScratch::new();
    let mut opt = OptScratch::new();
    let mut scratch = AnalysisScratch::new();
    let mut facts = Facts::default();
    let mut checker = FrameChecker::new();
    let (mut functions, mut failures) = (0, 0);
    for function in program.functions() {
        if function.graph(&mut builder, &mut graph).is_err() {
            continue;
        }
        fd_x86::lift(&graph, &code, abi, &mut func, &mut lift);
        optimize(&mut func, &mut opt);
        optimized.clone_from(&func);
        analyze(&mut func, abi, &ctx, &mut facts, &mut scratch);
        functions += 1;
        if let Err(violations) = verify(&func) {
            failures += 1;
            eprintln!("{path} {:#x}: verifier: {}", function.entry().0, violations[0]);
            continue;
        }
        let options = FrameCheckOptions {
            runs: 4,
            seed: function.entry().0,
            step_limit: 4_000,
            sp: abi.sp,
            shadow_space: abi.shadow_space,
            object_bytes: 64,
            escape_rule: rule,
            frame: &facts.frame,
            is_check: Some(&is_check),
            canary: sources,
            independent_answers: false,
        };
        if let Err(mismatch) = checker.check(&optimized, &func, &options) {
            failures += 1;
            eprintln!("{path} {:#x}: {mismatch}", function.entry().0);
        }
    }
    (functions, failures)
}

#[test]
fn corpus_functions_verify_and_agree() {
    let Ok(corpus) = std::env::var("FD_CORPUS") else {
        eprintln!("FD_CORPUS is not set: skipping the corpus test");
        return;
    };
    let binaries =
        ["small/m-gcc-O2", "small/m-gcc-O0", "small/m-clang-O2", "small/m-pe-O2.exe", "bin/lua-gcc-O2"];
    for binary in binaries {
        for rule in [EscapeRule::WholeFrame, EscapeRule::Floor] {
            let (functions, failures) = check_binary(&format!("{corpus}/{binary}"), rule);
            eprintln!("{binary} {rule:?}: {functions} functions, {failures} failures");
            assert!(functions > 20, "{binary}: too few functions");
            assert_eq!(failures, 0, "{binary} {rule:?}");
        }
    }
}
