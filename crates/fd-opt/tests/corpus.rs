//! `optimize` on real lifted functions: every function `fd-discover` finds in the corpus binaries
//! is lifted with `fd-x86`, optimized, verified (V2) and compared with the lifted function on random
//! register states (V3). Needs `FD_CORPUS`; without it the test prints a notice and passes.

use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_image::{Abi, Image};
use fd_ir::{Function, RegSet};
use fd_opt::equiv::{EquivChecker, EquivOptions};
use fd_opt::{OptScratch, optimize, simplify};
use fd_x86::{ISA, LiftScratch, SYSV, WIN64, lift};

#[test]
fn lifted_corpus_functions_keep_their_behaviour() {
    let Some(corpus) = std::env::var_os("FD_CORPUS") else {
        println!("FD_CORPUS is not set: skipping the corpus test");
        return;
    };
    let corpus = std::path::PathBuf::from(corpus);
    let files = [
        "small/m-gcc-O2",
        "small/m-gcc-O0",
        "small/m-clang-O2",
        "small/m-pe-O2.exe",
        "small/cpp-gcc-O2",
        "bin/lua-gcc-O2",
    ];
    let mut scratch = OptScratch::new();
    let mut lift_scratch = LiftScratch::new();
    let mut builder = FuncGraphBuilder::new();
    let mut graph = FuncGraph::new();
    let (mut lifted, mut optimized) = (Function::new(&ISA), Function::new(&ISA));
    let mut checker = EquivChecker::new();
    let mut functions = 0;
    for file in files {
        let path = corpus.join(file);
        let image = Image::open(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
        let mut skip = RegSet::EMPTY;
        skip.insert(abi.sp);
        let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
        let program = fd_discover::discover(&image, &fd_discover::Options::default())
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        for function in program.functions() {
            function.graph(&mut builder, &mut graph).expect("a valid graph");
            let start = function.entry().0;
            lift(&graph, &code, abi, &mut lifted, &mut lift_scratch);
            lifted.compact_into(&mut optimized);
            optimize(&mut optimized, &mut scratch);
            if let Err(violations) = fd_ir::verify(&optimized) {
                panic!("{file} {start:#x}: the result does not verify: {}", violations[0]);
            }
            let options = EquivOptions {
                runs: 6,
                seed: start,
                step_limit: 3000,
                scribble_skip: skip,
                ..EquivOptions::default()
            };
            if let Err(mismatch) = checker.check(&lifted, &optimized, &options) {
                panic!("{file} {start:#x}: {mismatch}");
            }
            let again = simplify(&mut optimized, &mut scratch.simplify);
            assert_eq!(
                again.total_fired(),
                0,
                "{file} {start:#x}: simplify is not idempotent: {:?}",
                again.fired
            );
            functions += 1;
        }
    }
    println!("{functions} corpus functions optimized, verified and compared");
    assert!(functions > 1000);
}
