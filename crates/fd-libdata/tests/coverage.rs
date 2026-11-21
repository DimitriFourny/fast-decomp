//! Coverage on the corpus: for each binary, how many of its imports resolve to a prototype (or,
//! for data imports, to a typed data symbol). Needs `FD_CORPUS`; prints a report.
//!
//!   FD_CORPUS=/path/to/corpus cargo test -p fd-libdata --test coverage -- --nocapture
//!
//! Imports are read with binutils (`objdump -p` for PE, `readelf --dyn-syms` for ELF) and, for
//! Mach-O, from the symbol table directly: this crate does not depend on `fd-image`.

use std::path::Path;
use std::process::Command;

use fd_libdata::{Abi, Library};

struct Import {
    name: String,
    library: Option<String>,
    /// `Some(true)`: a function, `Some(false)`: a data object, `None`: the container does not say.
    function: Option<bool>,
}

fn tool(program: &str, args: &[&str], file: &Path) -> String {
    let output = Command::new(program)
        .args(args)
        .arg(file)
        .output()
        .unwrap_or_else(|error| panic!("{program}: {error}"));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `objdump -p`: a `DLL Name:` line, then `vma ordinal hint name` rows until a blank line.
fn pe_imports(file: &Path) -> Vec<Import> {
    let mut imports = Vec::new();
    let mut dll = None;
    for line in tool("objdump", &["-p"], file).lines() {
        if let Some(name) = line.trim().strip_prefix("DLL Name: ") {
            dll = Some(name.to_owned());
        } else if line.trim().is_empty() || line.starts_with("The Export") {
            dll = None;
        } else if let Some(library) = &dll {
            let words: Vec<&str> = line.split_whitespace().collect();
            if let [vma, _ordinal, hint, name] = words.as_slice()
                && u64::from_str_radix(vma, 16).is_ok()
                && u32::from_str_radix(hint, 16).is_ok()
            {
                let (name, library) = ((*name).to_owned(), Some(library.clone()));
                imports.push(Import { name, library, function: None });
            }
        }
    }
    imports
}

/// `readelf --dyn-syms -W`: undefined symbols, with their version suffix.
fn elf_imports(file: &Path) -> Vec<Import> {
    let mut imports = Vec::new();
    for line in tool("readelf", &["--dyn-syms", "-W"], file).lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [_, _, _, kind, _bind, _, "UND", name, ..] = words.as_slice() else { continue };
        let function = match *kind {
            "FUNC" => true,
            "OBJECT" | "TLS" => false,
            // Untyped weak references (`__gmon_start__`, `_ITM_registerTMCloneTable`): hooks the
            // startup files test for, not imports the program's code calls.
            _ => continue,
        };
        imports.push(Import { name: (*name).to_owned(), library: None, function: Some(function) });
    }
    imports
}

/// The undefined external symbols of a 64-bit little-endian Mach-O image with their two-level
/// namespace library (`LC_SYMTAB` entries, library ordinal in `n_desc`).
fn macho_imports(file: &Path) -> Vec<Import> {
    let data = std::fs::read(file).unwrap_or_default();
    let u32_at =
        |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let text_at = |at: usize| {
        let bytes = data.get(at..).unwrap_or(&[]);
        let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    };
    let mut imports = Vec::new();
    if u32_at(0) != Some(0xfeed_facf) {
        return imports;
    }
    let mut dylibs = Vec::new();
    let mut symtab = None;
    let mut at = 32;
    for _ in 0..u32_at(16).unwrap_or(0) {
        let (Some(command), Some(size)) = (u32_at(at), u32_at(at + 4)) else { break };
        match command & 0x7fff_ffff {
            // LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, LC_REEXPORT_DYLIB, LC_LAZY_LOAD_DYLIB
            0xc | 0x18 | 0x1f | 0x20 => dylibs.push(text_at(at + u32_at(at + 8).unwrap_or(0))),
            2 => symtab = Some((u32_at(at + 8), u32_at(at + 12), u32_at(at + 16))),
            _ => {}
        }
        at += size.max(8);
    }
    let Some((Some(symbols), Some(count), Some(strings))) = symtab else { return imports };
    for index in 0..count {
        let entry = symbols + index * 16;
        let (Some(name), Some(&kind)) = (u32_at(entry), data.get(entry + 4)) else { break };
        let ordinal = data.get(entry + 7).copied().unwrap_or(0) as usize;
        // N_EXT set, type N_UNDF, not a debugging entry.
        if kind & 0xe0 == 0 && kind & 0x0e == 0 && kind & 1 == 1 {
            let library = ordinal.checked_sub(1).and_then(|at| dylibs.get(at)).cloned();
            let name = text_at(strings + name);
            // The lazy-binding helper the linker references from `__stub_helper`: not called
            // as a C function.
            if name != "dyld_stub_binder" {
                imports.push(Import { name, library, function: None });
            }
        }
    }
    imports
}

struct Coverage {
    functions: usize,
    resolved: usize,
    data: usize,
    data_resolved: usize,
    noreturn: usize,
    unresolved: Vec<String>,
}

fn coverage(abi: Abi, imports: &[Import]) -> Coverage {
    let library = Library::for_abi(abi);
    let mut coverage = Coverage {
        functions: 0,
        resolved: 0,
        data: 0,
        data_resolved: 0,
        noreturn: 0,
        unresolved: Vec::new(),
    };
    for import in imports {
        let dll = import.library.as_deref();
        let prototype = library.lookup(&import.name, dll);
        let variable = library.variable(&import.name, dll);
        // Without a symbol type, a name with a typed data symbol and no prototype is data.
        let is_function = import.function.unwrap_or(prototype.is_some() || variable.is_none());
        if library.is_noreturn(&import.name, dll) {
            coverage.noreturn += 1;
        }
        let resolved = if is_function {
            coverage.functions += 1;
            coverage.resolved += usize::from(prototype.is_some());
            prototype.is_some()
        } else {
            coverage.data += 1;
            coverage.data_resolved += usize::from(variable.is_some());
            variable.is_some()
        };
        if !resolved {
            let library =
                import.library.as_deref().map(|library| library.rsplit('/').next().unwrap_or(library));
            coverage.unresolved.push(match library {
                Some(library) => format!("{library}!{}", import.name),
                None => import.name.clone(),
            });
        }
    }
    coverage
}

fn report(corpus: &Path, relative: &str) -> Option<Coverage> {
    let file = corpus.join(relative);
    let magic = std::fs::read(&file).ok()?.get(..4)?.to_vec();
    let (abi, imports) = match magic.as_slice() {
        [b'M', b'Z', ..] => (Abi::Win64, pe_imports(&file)),
        [0x7f, b'E', b'L', b'F'] => (Abi::SysV, elf_imports(&file)),
        [0xcf, 0xfa, 0xed, 0xfe] => (Abi::DarwinArm64, macho_imports(&file)),
        _ => return None,
    };
    // Cost of resolving every import on a library nobody used yet (the families the binary
    // imports from are decoded on the way), then of the lookups alone.
    let fresh = Library::build(abi, fd_libdata::sources());
    let resolve = |library: &Library| {
        let start = std::time::Instant::now();
        let found =
            imports.iter().filter(|import| library.lookup(&import.name, import.library.as_deref()).is_some());
        (found.count(), start.elapsed())
    };
    let (_, first) = resolve(&fresh);
    let (_, again) = resolve(&fresh);
    let coverage = coverage(abi, &imports);
    let percent =
        |part: usize, whole: usize| if whole == 0 { 100.0 } else { 100.0 * part as f64 / whole as f64 };
    println!(
        "{relative}: {}/{} imported functions have a prototype ({:.1}%), {}/{} data imports are typed, {} noreturn",
        coverage.resolved,
        coverage.functions,
        percent(coverage.resolved, coverage.functions),
        coverage.data_resolved,
        coverage.data,
        coverage.noreturn,
    );
    println!(
        "  lookups: first pass {:.2} ms (decodes the families used), then {:.0} ns per lookup",
        first.as_secs_f64() * 1e3,
        again.as_nanos() as f64 / imports.len().max(1) as f64
    );
    if !coverage.unresolved.is_empty() {
        let shown: Vec<&str> = coverage.unresolved.iter().take(400).map(String::as_str).collect();
        let more = coverage.unresolved.len() - shown.len();
        println!(
            "  unresolved: {}{}",
            shown.join(" "),
            if more > 0 { format!(" ... and {more} more") } else { String::new() }
        );
    }
    Some(coverage)
}

#[test]
fn corpus_import_coverage() {
    let Some(corpus) = std::env::var_os("FD_CORPUS") else {
        println!("SKIPPED: FD_CORPUS is not set");
        return;
    };
    let corpus = Path::new(&corpus);
    let binaries = [
        "bin/sqlite-gcc-O2",
        "bin/sqlite-gcc-O2-distro",
        "bin/sqlite-clang-O2",
        "bin/sqlite-pe-O2.exe",
        "bin/sqlite-macho-arm64-O2",
        "bin/lua-gcc-O2",
        "bin/lua-pe-O2.exe",
        "bin/lua-macho-arm64-O2",
        "bin/minigzip-gcc-O2",
        "small/m-gcc-O2",
        "small/m-pe-O2.exe",
        "small/m-macho-arm64-O2",
        "small/cpp-gcc-O2",
        "small/cpp-macho-arm64-O2",
        "big/godot-win64.exe",
        "big/node",
        "big/bun",
        "big/zig",
    ];
    let mut seen = 0;
    for relative in binaries {
        match report(corpus, relative) {
            Some(coverage) => {
                seen += 1;
                // The C programs of the corpus import nothing exotic.
                if relative.starts_with("bin/") || relative.starts_with("small/m-") {
                    let rate = coverage.resolved as f64 / coverage.functions.max(1) as f64;
                    assert!(rate >= 0.9, "{relative}: only {:.0}% of the imports resolve", rate * 100.0);
                }
            }
            None => println!("{relative}: not found or not an image"),
        }
    }
    assert!(seen > 0, "no corpus binary found under {}", corpus.display());
}
