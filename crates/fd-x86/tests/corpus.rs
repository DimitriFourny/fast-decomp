//! The lifter over the corpus binaries (needs `FD_CORPUS`): every function `fd-discover` finds in
//! every x86-64 binary of the `small` and `bin` tiers lifts to IR the verifier accepts, with the
//! coverage the documentation states.
//!
//! ```sh
//! FD_CORPUS=/path/to/corpus cargo test -p fd-x86 --test corpus -- --nocapture
//! ```

use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_image::{Abi, Image};
use fd_ir::{Function, Verifier};
use fd_testkit::corpus::{Target, Tier, binaries};
use fd_testkit::skip_without_corpus;
use fd_x86::{ISA, LiftScratch, LiftStats, SYSV, WIN64, lift};

#[test]
fn corpus_functions_lift_and_verify() {
    let corpus = skip_without_corpus!();
    let mut builder = FuncGraphBuilder::new();
    let mut graph = FuncGraph::new();
    let mut func = Function::new(&ISA);
    let mut scratch = LiftScratch::new();
    let mut verifier = Verifier::new();
    let mut violations = Vec::new();
    let mut checked = 0;
    for binary in binaries(&corpus) {
        if binary.tier == Tier::Big || !matches!(binary.target, Target::ElfX64 | Target::PeX64) {
            continue;
        }
        let image = Image::open(&binary.path).expect("corpus binary loads");
        let abi = if image.abi() == Abi::Win64 { &WIN64 } else { &SYSV };
        let mut total = LiftStats::default();
        let mut functions = 0;
        let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
        let program = fd_discover::discover(&image, &fd_discover::Options::default()).expect("discovery");
        for function in program.functions() {
            function.graph(&mut builder, &mut graph).expect("a valid graph");
            let start = function.entry();
            let stats = lift(&graph, &code, abi, &mut func, &mut scratch);
            verifier.verify(&func, &mut violations);
            assert!(violations.is_empty(), "{} function {start}: {}", binary.name, violations[0]);
            assert_eq!(stats.exact + stats.intrinsic + stats.unknown, stats.machine_insts);
            assert_eq!(
                scratch
                    .diagnostics
                    .iter()
                    .filter(|d| matches!(
                        d.code,
                        fd_core::DiagCode::Internal | fd_core::DiagCode::GraphMismatch
                    ))
                    .count(),
                0
            );
            total.add(&stats);
            functions += 1;
        }
        let unknown = 100.0 * f64::from(total.unknown) / f64::from(total.machine_insts.max(1));
        println!(
            "{}: {functions} functions, {} instructions, {unknown:.3}% unknown, {:.2} IR instructions each",
            binary.name,
            total.machine_insts,
            f64::from(total.ir_insts) / f64::from(total.machine_insts.max(1))
        );
        // The mingw C runtime linked into the PE binaries uses x87, which is not lifted; nothing
        // else in the corpus is unknown beyond a handful of instructions.
        let limit = if binary.target == Target::PeX64 { 6.0 } else { 0.1 };
        assert!(unknown < limit, "{}: {unknown}% unknown", binary.name);
        assert!(functions > 10);
        checked += 1;
    }
    assert!(checked >= 10, "only {checked} corpus binaries found");
}
