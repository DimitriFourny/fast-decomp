//! Runs the whole chain on real code and checks every emitted function: discovery, lift,
//! `fd_opt::optimize`, `structure`, `emit` (no analysis facts), the AST-vs-IR trace check and a
//! bracket balance check of the text.
//!
//! ```text
//! cargo run --release -p fd-emit --example emit_corpus -- FILE [--limit N] [--seeds N] [--raw]
//!     [--show ADDR]... [--dump DIR]
//! ```
//!
//! `--show` prints the text of the functions at the given addresses (hex), `--dump` writes every
//! function's text to `DIR/<address>.c`.

use std::time::{Duration, Instant};

use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_discover::Program;
use fd_emit::{AstChecker, EmitInput, EmitOptions, EmitScratch, Facts, Names};
use fd_image::{Bytes, Image, SymbolKind};
use fd_ir::{Cfg, DomTree, Function};
use fd_opt::OptScratch;
use fd_structure::{Regions, StructureScratch, structure, verify_regions};

fn usage() -> ! {
    eprintln!("usage: emit_corpus FILE [--limit N] [--seeds N] [--raw] [--show ADDR]... [--dump DIR]");
    std::process::exit(2)
}

fn identifier(name: &str) -> Option<&str> {
    let mut bytes = name.bytes();
    let ok = bytes.next().is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric());
    ok.then_some(name)
}

/// Names from the image and the discovered program: symbols, import stubs, data symbols and
/// string literals in read-only data.
struct ImageNames<'a> {
    image: &'a Image,
    program: &'a Program,
}

impl Names for ImageNames<'_> {
    fn function_name(&self, va: Va) -> Option<&str> {
        let function = self.program.function(self.program.function_at(va)?);
        if let Some(name) = function.name() {
            return identifier(name);
        }
        let import = self.image.import_by_index(function.thunk_import()?)?;
        identifier(import.name)
    }

    fn import_name(&self, va: Va) -> Option<&str> {
        identifier(self.image.import_by_slot(va.0)?.name)
    }

    fn import_at(&self, site: Va) -> Option<&str> {
        identifier(self.image.import_by_index(self.program.import_at(site)?)?.name)
    }

    fn data_name(&self, va: Va) -> Option<&str> {
        let symbol = self.image.symbols_at(va.0).find(|symbol| symbol.kind == SymbolKind::Object)?;
        identifier(symbol.name)
    }

    fn accessed_address(&self, va: Va) -> fd_emit::AddressKind {
        match self.image.mapping_at(va.0) {
            Some(mapping) if mapping.perm.executable() => fd_emit::AddressKind::Code,
            Some(_) => fd_emit::AddressKind::Data,
            None => fd_emit::AddressKind::Unknown,
        }
    }

    fn string_literal(&self, va: Va) -> Option<&[u8]> {
        let mapping = self.image.mapping_at(va.0)?;
        if !mapping.perm.readable() || mapping.perm.writable() || mapping.perm.executable() {
            return None;
        }
        let bytes = self.image.bytes_from(va.0)?;
        let window = &bytes[..bytes.len().min(4097)];
        let len = window.iter().position(|&b| b == 0)?;
        let text = &window[..len];
        let printable = text.iter().all(|&b| matches!(b, b'\t' | b'\n' | b'\r' | 0x20..=0x7e));
        (len >= 4 && printable).then_some(text)
    }
}

/// Bracket and quote balance of the text, and no trailing whitespace.
fn balanced(text: &str) -> bool {
    let mut depth = [0i64; 3];
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => loop {
                match chars.next() {
                    Some('\\') => {
                        chars.next();
                    }
                    Some('"') => break,
                    Some('\n') | None => return false,
                    _ => {}
                }
            },
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                loop {
                    match chars.next() {
                        Some('/') if previous == '*' => break,
                        Some(c) => previous = c,
                        None => return false,
                    }
                }
            }
            '(' => depth[0] += 1,
            ')' => depth[0] -= 1,
            '[' => depth[1] += 1,
            ']' => depth[1] -= 1,
            '{' => depth[2] += 1,
            '}' => depth[2] -= 1,
            _ => {}
        }
        if depth.iter().any(|&d| d < 0) {
            return false;
        }
    }
    depth == [0; 3] && !text.lines().any(|line| line.ends_with(' '))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut file, mut limit, mut seeds, mut raw) = (None, usize::MAX, 4u64, false);
    let mut show = Vec::new();
    let mut dump = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--limit" => limit = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--seeds" => seeds = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--raw" => raw = true,
            "--show" => {
                let value = args.next().unwrap_or_else(|| usage());
                let hex = value.trim_start_matches("0x");
                show.push(u64::from_str_radix(hex, 16).unwrap_or_else(|_| usage()));
            }
            "--dump" => dump = Some(args.next().unwrap_or_else(|| usage())),
            _ if file.is_none() && !arg.starts_with("--") => file = Some(arg),
            _ => usage(),
        }
    }
    let Some(file) = file else { usage() };
    let image = Image::open(&file).unwrap_or_else(|error| {
        eprintln!("{file}: {error}");
        std::process::exit(1)
    });
    let abi = match image.abi() {
        fd_image::Abi::Win64 => &fd_x86::WIN64,
        _ => &fd_x86::SYSV,
    };
    let library = fd_libdata::Library::for_abi(match image.abi() {
        fd_image::Abi::Win64 => fd_libdata::Abi::Win64,
        _ => fd_libdata::Abi::SysV,
    });
    let noreturn = |name: &str, lib: Option<&str>| library.is_noreturn(name, lib);
    let options = fd_discover::Options { noreturn_import: &noreturn, ..fd_discover::Options::default() };
    let program = fd_discover::discover(&image, &options).unwrap_or_else(|error| {
        eprintln!("{file}: {error}");
        std::process::exit(1)
    });
    let names = ImageNames { image: &image, program: &program };
    if let Some(dir) = &dump {
        std::fs::create_dir_all(dir).expect("dump directory");
    }

    let code = |va: Va, len: usize| match image.bytes_at(va.0, len as u64) {
        Bytes::Mapped(bytes) => Some(bytes),
        _ => None,
    };
    let (mut builder, mut graph) = (FuncGraphBuilder::new(), FuncGraph::new());
    let mut lift = fd_x86::LiftScratch::new();
    let mut func = Function::new(&fd_x86::ISA);
    let mut opt = OptScratch::new();
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    let (mut regions, mut structure_scratch) = (Regions::new(), StructureScratch::new());
    let mut scratch = EmitScratch::new();
    let mut checker = AstChecker::new();
    let seed_list: Vec<u64> = (1..=seeds).collect();
    let mut text = String::new();

    let (mut functions, mut insts, mut bytes, mut failures, mut unbalanced) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut totals = fd_emit::EmitStats::default();
    let mut emit_time = Duration::ZERO;
    let mut check_time = Duration::ZERO;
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
        if let Err(error) = verify_regions(&func, &cfg, &regions) {
            println!("{:#x}: region tree: {error}", function.entry().0);
            failures += 1;
            continue;
        }
        let facts = Facts::default();
        let options = EmitOptions { raw, ..EmitOptions::default() };
        let input = EmitInput {
            func: &func,
            cfg: &cfg,
            dom: &dom,
            regions: &regions,
            abi,
            facts: &facts,
            names: &names,
            options,
        };
        text.clear();
        let clock = Instant::now();
        let stats = fd_emit::emit(&input, &mut text, &mut scratch);
        emit_time += clock.elapsed();
        functions += 1;
        insts += func.num_live_insts() as u64;
        bytes += text.len() as u64;
        for (total, value) in [
            (&mut totals.statements, stats.statements),
            (&mut totals.vars, stats.vars),
            (&mut totals.copies, stats.copies),
            (&mut totals.coalesced, stats.coalesced),
            (&mut totals.temps, stats.temps),
            (&mut totals.gotos, stats.gotos),
            (&mut totals.unknowns, stats.unknowns),
            (&mut totals.indirect_jumps, stats.indirect_jumps),
            (&mut totals.rotated, stats.rotated),
            (&mut totals.undefs, stats.undefs),
        ] {
            *total += value;
        }
        if !balanced(&text) {
            unbalanced += 1;
            println!("{:#x}: unbalanced text", function.entry().0);
        }
        if show.contains(&function.entry().0) {
            println!("{text}");
        }
        if let Some(dir) = &dump {
            std::fs::write(format!("{dir}/{:x}.c", function.entry().0), &text).expect("dump");
        }
        let clock = Instant::now();
        let checked = checker.check(&input, &mut scratch, &seed_list);
        check_time += clock.elapsed();
        if let Err(error) = checked {
            failures += 1;
            if failures <= 10 {
                println!("{:#x}: {error}", function.entry().0);
            }
        }
    }
    println!(
        "{file}: {functions} functions, {insts} IR instructions, {bytes} bytes of text, {failures} check failures, \
         {unbalanced} unbalanced"
    );
    println!(
        "statements {} vars {} copies {} coalesced {} temps {} gotos {} unknowns {} indirect jumps {} undefs {} rotated loops {}",
        totals.statements,
        totals.vars,
        totals.copies,
        totals.coalesced,
        totals.temps,
        totals.gotos,
        totals.unknowns,
        totals.indirect_jumps,
        totals.undefs,
        totals.rotated
    );
    println!(
        "emit {:.1} ms ({:.2} M IR instructions/s), AST check {:.1} ms",
        emit_time.as_secs_f64() * 1e3,
        insts as f64 / emit_time.as_secs_f64().max(1e-9) / 1e6,
        check_time.as_secs_f64() * 1e3
    );
}
