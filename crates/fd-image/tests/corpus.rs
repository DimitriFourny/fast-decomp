//! Loads every corpus binary and cross-checks it against binutils. Needs `FD_CORPUS`.
//!
//! `corpus/bin` and `corpus/small` are fully cross-checked, including a disassembly of all code
//! to check every call that objdump resolves to a PLT stub. `corpus/big` is cross-checked without
//! the full disassembly (the PLT sections are still disassembled).

mod support;

use std::path::{Path, PathBuf};
use std::time::Instant;

use fd_image::{Format, HintSource, Image};
use support::binutils;

fn binaries(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        // Follows the symlinks of corpus/big; sources and build products are skipped by magic.
        .filter(|path| path.is_file() && is_binary(path))
        .collect();
    files.sort();
    files
}

fn is_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    let read = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic));
    read.is_ok() && (magic == *b"\x7fELF" || magic[..2] == *b"MZ" || magic == [0xcf, 0xfa, 0xed, 0xfe])
}

fn check_dir(dir: &str, full_disassembly: bool) {
    let Some(corpus) = support::corpus() else { return };
    let files = binaries(&corpus.join(dir));
    assert!(!files.is_empty(), "no binaries under {}", corpus.join(dir).display());
    for path in files {
        let start = Instant::now();
        let image = Image::open(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let load = start.elapsed();
        assert_eq!(image.warnings(), [], "{}", path.display());
        common_invariants(&path, &image);
        let checked = match image.format() {
            Format::Elf => binutils::check_elf(&path, &image, full_disassembly),
            Format::Pe => binutils::check_pe(&path, &image),
            // No host tool reads Mach-O; the fixture tests cover the format.
            Format::MachO => binutils::Checked::default(),
        };
        println!("{} loaded in {:.3} ms: {checked:?}", path.display(), load.as_secs_f64() * 1e3);
    }
}

/// Properties every image has, whatever its format.
fn common_invariants(path: &Path, image: &Image) {
    let name = path.display();
    let mappings = image.mappings();
    assert!(mappings.windows(2).all(|w| w[0].end() <= w[1].va), "{name}: mappings are sorted and disjoint");
    let entry = image.entry().unwrap_or_else(|| panic!("{name}: no entry point"));
    assert!(image.is_executable(entry));
    assert!(image.bytes_from(entry).is_some_and(|code| !code.is_empty()));
    let hints = image.function_hints();
    assert!(
        hints.windows(2).all(|w| (w[0].start, w[0].source) <= (w[1].start, w[1].source)),
        "{name}: hints are sorted"
    );
    assert!(hints.iter().all(|h| image.is_executable(h.start) && h.end().is_none_or(|end| end > h.start)));
    // An unwind table yields hints whenever the file has one (bun is built without `.eh_frame`).
    let has_unwind_table = image.sections().any(|s| matches!(s.name, ".eh_frame" | ".pdata") && s.size > 0);
    assert_eq!(
        hints.iter().any(|h| matches!(h.source, HintSource::EhFrame | HintSource::Pdata)),
        has_unwind_table,
        "{name}"
    );
    for import in image.imports() {
        assert!(image.mapping_at(import.slot).is_some(), "{name}: import slot {:#x} is mapped", import.slot);
        assert!(image.import_by_slot(import.slot).is_some());
        if let Some(stub) = import.stub {
            assert!(image.is_executable(stub));
            assert_eq!(image.import_by_stub(stub).map(|i| i.name), Some(import.name));
        }
    }
    for slot in image.pointer_slots().iter().step_by((image.pointer_slots().len() / 5000).max(1)) {
        assert!(image.mapping_at(slot.slot).is_some(), "{name}: pointer slot {:#x} is mapped", slot.slot);
        assert_eq!(image.read_pointer(slot.slot).is_none(), image.import_by_slot(slot.slot).is_some());
    }
    assert!(image.sections().len() > 0);
}

#[test]
fn corpus_bin() {
    check_dir("bin", true);
}

#[test]
fn corpus_small() {
    check_dir("small", true);
}

#[test]
fn corpus_big() {
    check_dir("big", false);
}
