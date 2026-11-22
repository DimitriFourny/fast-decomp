//! Real code: discovery, lift, `fd_opt::optimize`, `structure` and `emit` on corpus binaries,
//! with the AST-vs-IR check on every function. Skipped with a notice when `FD_CORPUS` is unset.

mod support;

use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_emit::{AstChecker, EmitInput, EmitOptions, EmitScratch, Facts, NoNames};
use fd_image::{Bytes, Image};
use fd_ir::{Cfg, DomTree, Function};
use fd_opt::OptScratch;
use fd_structure::{Regions, StructureScratch, structure, verify_regions};

/// Emits and checks the first `limit` functions of `file`; returns how many were checked.
fn check_binary(file: &str, limit: usize) -> usize {
    let Ok(corpus) = std::env::var("FD_CORPUS") else {
        println!("FD_CORPUS is not set: skipping {file}");
        return 0;
    };
    let path = format!("{corpus}/{file}");
    let image = Image::open(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let abi = if image.abi() == fd_image::Abi::Win64 { &fd_x86::WIN64 } else { &fd_x86::SYSV };
    let program = fd_discover::discover(&image, &fd_discover::Options::default()).expect("discover");
    let code = |va: Va, len: usize| match image.bytes_at(va.0, len as u64) {
        Bytes::Mapped(bytes) => Some(bytes),
        _ => None,
    };
    let (mut builder, mut graph) = (FuncGraphBuilder::new(), FuncGraph::new());
    let (mut lift, mut opt) = (fd_x86::LiftScratch::new(), OptScratch::new());
    let mut func = Function::new(&fd_x86::ISA);
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    let (mut regions, mut structure_scratch) = (Regions::new(), StructureScratch::new());
    let (mut scratch, mut checker, mut text) = (EmitScratch::new(), AstChecker::new(), String::new());
    let mut checked = 0;
    for function in program.functions().take(limit) {
        if function.graph(&mut builder, &mut graph).is_err() {
            continue;
        }
        fd_x86::lift(&graph, &code, abi, &mut func, &mut lift);
        fd_opt::optimize(&mut func, &mut opt);
        func.va = function.entry();
        cfg.compute(&func);
        dom.compute(&func, &cfg);
        structure(&func, &cfg, &dom, &mut regions, &mut structure_scratch);
        verify_regions(&func, &cfg, &regions).unwrap_or_else(|error| panic!("{:#x}: {error}", func.va.0));
        let facts = Facts::default();
        let input = EmitInput {
            func: &func,
            cfg: &cfg,
            dom: &dom,
            regions: &regions,
            abi,
            facts: &facts,
            names: &NoNames,
            options: EmitOptions::default(),
        };
        text.clear();
        fd_emit::emit(&input, &mut text, &mut scratch);
        if let Err(error) = support::balanced(&text) {
            panic!("{file} {:#x}: {error}\n{text}", func.va.0);
        }
        if let Err(error) = checker.check(&input, &mut scratch, &[1, 2]) {
            panic!("{file} {:#x}: {error}\n{text}", func.va.0);
        }
        checked += 1;
    }
    println!("{file}: {checked} functions emitted and checked");
    checked
}

#[test]
fn small_binaries_behave_like_their_ir() {
    for file in ["small/m-gcc-O2", "small/m-clang-O2", "small/m-pe-O2.exe"] {
        check_binary(file, usize::MAX);
    }
}

#[test]
fn sqlite_functions_behave_like_their_ir() {
    check_binary("bin/sqlite-gcc-O2", 300);
}
