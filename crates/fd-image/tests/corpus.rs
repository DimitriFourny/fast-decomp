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

/// Which tiers a corpus must have: `small/` and `bin/` are required, `big/` (large downloads) is
/// optional and its check is skipped with a notice when the directory is missing or empty.
#[derive(Clone, Copy, PartialEq)]
enum Tier {
    Required,
    Optional,
}

fn check_dir(dir: &str, full_disassembly: bool, tier: Tier) {
    let Some(corpus) = support::corpus() else { return };
    check_dir_in(&corpus, dir, full_disassembly, tier);
}

fn check_dir_in(corpus: &Path, dir: &str, full_disassembly: bool, tier: Tier) {
    let dir = corpus.join(dir);
    if tier == Tier::Optional && !dir.is_dir() {
        eprintln!("skipped: {} does not exist", dir.display());
        return;
    }
    let files = binaries(&dir);
    if tier == Tier::Optional && files.is_empty() {
        eprintln!("skipped: no binaries under {}", dir.display());
        return;
    }
    assert!(!files.is_empty(), "no binaries under {}", dir.display());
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
    check_dir("bin", true, Tier::Required);
}

#[test]
fn corpus_small() {
    check_dir("small", true, Tier::Required);
}

#[test]
fn corpus_big() {
    check_dir("big", false, Tier::Optional);
}

/// A corpus without the large downloads: `big/` missing, then empty, is skipped, not a failure.
#[test]
fn optional_tier_missing_or_empty_is_skipped() {
    let corpus = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fd-image-corpus-without-big");
    let _ = std::fs::remove_dir_all(&corpus);
    std::fs::create_dir_all(&corpus).expect("scratch corpus");
    check_dir_in(&corpus, "big", false, Tier::Optional);
    std::fs::create_dir_all(corpus.join("big")).expect("empty big/");
    std::fs::write(corpus.join("big/notes.txt"), "not a binary").expect("a file that is no binary");
    check_dir_in(&corpus, "big", false, Tier::Optional);
    let _ = std::fs::remove_dir_all(&corpus);
}

/// A required tier stays required: an empty `bin/` fails the check.
#[test]
#[should_panic(expected = "no binaries under")]
fn required_tier_empty_fails() {
    let corpus = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fd-image-corpus-empty-bin");
    std::fs::create_dir_all(corpus.join("bin")).expect("empty bin/");
    check_dir_in(&corpus, "bin", true, Tier::Required);
}

/// No host tool reads Mach-O, but the corpus keeps what open-decomp (an independent
/// implementation) exported for one Mach-O binary: its imports with slot and stub addresses, and
/// its exports.
#[test]
fn corpus_macho_matches_the_open_decomp_export() {
    let Some(corpus) = support::corpus() else { return };
    let reference = corpus.join("small/exp-m-macho-arm64-O2");
    let Ok(imports) = std::fs::read_to_string(reference.join("imports.tsv")) else {
        eprintln!("skipped: no open-decomp export under {}", reference.display());
        return;
    };
    let image = Image::open(corpus.join("small/m-macho-arm64-O2")).unwrap();
    let address = |text: &str| u64::from_str_radix(text.trim_start_matches("0x"), 16).ok();

    // name, library, slot, stub (empty when there is none); names without the Mach-O underscore.
    let mut expected: Vec<_> = imports
        .lines()
        .skip(1)
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .map(|f| (f[0].to_string(), f[1].to_string(), address(f[2]).unwrap(), address(f[3])))
        .collect();
    let strip = |name: &str| name.strip_prefix('_').unwrap_or(name).to_string();
    let mut actual: Vec<_> =
        image.imports().map(|i| (strip(i.name), i.library.to_string(), i.slot, i.stub)).collect();
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected);

    let exports = std::fs::read_to_string(reference.join("exports.tsv")).unwrap();
    let mut expected: Vec<_> = exports
        .lines()
        .skip(1)
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .map(|f| (address(f[0]), f[1].to_string()))
        .collect();
    let mut actual: Vec<_> = image.exports().map(|e| (e.va, strip(e.name))).collect();
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected);
    println!(
        "m-macho-arm64-O2: {} imports and {} exports match open-decomp",
        image.imports().len(),
        actual.len()
    );
}
