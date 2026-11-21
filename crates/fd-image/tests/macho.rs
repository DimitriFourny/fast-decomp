//! Mach-O loading: the committed arm64 fixture (zig's linker: `LC_DYLD_INFO_ONLY`), the same
//! fixture inside fat files, and synthetic images for chained fixups, function starts,
//! data-in-code and hand-written opcode streams.

mod support;

use fd_image::{
    Abi, Arch, Binding, Bytes, DataKind, EntryKind, Format, HintSource, Image, LoadError, Perm, SectionKind,
    SymbolKind, SymbolSource, Table,
};
use support::synth::{self, CPU_ARM64, CPU_X86_64, MACHO_BASE, Macho, MachoSection, uleb};

const BASE: u64 = MACHO_BASE;

fn fixture() -> Image {
    let image = Image::open(support::fixtures().join("macho-arm64")).expect("fixture loads");
    assert_eq!(image.warnings(), []);
    assert_eq!((image.format(), image.arch(), image.abi()), (Format::MachO, Arch::Aarch64, Abi::Darwin));
    image
}

fn symbol_va(image: &Image, name: &str) -> u64 {
    image.symbols().find(|s| s.name == name).unwrap_or_else(|| panic!("no symbol {name}")).va
}

#[test]
fn zig_fixture() {
    let image = fixture();
    assert_eq!(image.image_base(), BASE);
    assert_eq!(image.libraries().collect::<Vec<_>>(), ["/usr/lib/libSystem.B.dylib"]);

    // Symbols keep their raw names (leading underscore) and are typed by their section.
    let main = image.symbol_at(symbol_va(&image, "_main")).unwrap();
    assert_eq!(
        (main.kind, main.binding, main.size, main.source),
        (SymbolKind::Function, Binding::Global, 0, SymbolSource::MachoSymtab)
    );
    let square = image.symbols().find(|s| s.name == "_square").unwrap();
    assert_eq!((square.kind, square.binding), (SymbolKind::Function, Binding::Local));
    let values = image.symbols().find(|s| s.name == "_local_values").unwrap();
    assert_eq!((values.kind, values.binding), (SymbolKind::Object, Binding::Local));
    assert_eq!(image.section_at(values.va).map(|s| (s.segment, s.name)), Some(("__TEXT", "__const")));
    let header = image.symbols().find(|s| s.name == "__mh_execute_header").unwrap();
    assert_eq!((header.va, header.kind), (BASE, SymbolKind::Object), "the header is not a function");

    // Imports called through stubs: lazy pointer slot, stub that loads it.
    let strlen = image.imports().find(|i| i.name == "_strlen").expect("_strlen");
    assert_eq!((strlen.library, strlen.weak, strlen.addend), ("/usr/lib/libSystem.B.dylib", false, 0));
    assert_eq!(image.section_at(strlen.slot).map(|s| s.name), Some("__la_symbol_ptr"));
    let stub = strlen.stub.expect("stub");
    assert_eq!(image.section_at(stub).map(|s| s.name), Some("__stubs"));
    assert_eq!(image.import_by_stub(stub).map(|i| i.name), Some("_strlen"));
    assert_eq!(image.import_by_slot(strlen.slot).map(|i| i.name), Some("_strlen"));
    assert_eq!(image.import_by_stub(stub + 4), None, "only the first instruction of a stub is its address");
    // A lazy pointer starts out pointing into the stub helper; when read by code it is the import.
    let helper = image.pointer_slot(strlen.slot).expect("lazy pointers are rebased");
    assert_eq!(image.section_at(helper).map(|s| s.name), Some("__stub_helper"));
    assert_eq!(image.read_pointer(strlen.slot), None);
    // Data imports live in the GOT and have no stub.
    let stderr = image.imports().find(|i| i.name == "___stderrp").expect("___stderrp");
    assert_eq!(stderr.stub, None);
    assert_eq!(image.section_at(stderr.slot).map(|s| s.name), Some("__got"));
    // The weak import appears twice: its address is tested (GOT) and it is called (stub).
    let weak: Vec<_> = image.imports().filter(|i| i.name == "_getentropy").collect();
    assert_eq!(weak.len(), 2);
    assert!(weak.iter().all(|i| i.weak));
    assert_eq!(weak.iter().filter(|i| i.stub.is_some()).count(), 1);
    assert_eq!(image.import_stubs().count(), image.imports().filter(|i| i.stub.is_some()).count());

    // The function-pointer table is two rebases.
    let table = symbol_va(&image, "_table");
    let targets: Vec<_> = image.pointer_slots_in(table..table + 16).iter().map(|p| p.target).collect();
    assert_eq!(targets, [symbol_va(&image, "_square"), symbol_va(&image, "_negate")]);
    assert_eq!(image.read_pointer(table + 8), Some(symbol_va(&image, "_negate")));

    // Entry points: LC_MAIN and the constructor from __mod_init_func.
    let entries: Vec<_> = image.entry_points().iter().map(|e| (e.va, e.kind)).collect();
    let init =
        image.symbols().find(|s| s.name.starts_with("___GLOBAL_init")).expect("the constructor wrapper").va;
    assert_eq!(entries, [(main.va, EntryKind::Main), (init, EntryKind::InitArray)]);

    // Exports come from the trie: names are assembled from its edges.
    let exports: Vec<_> = image.exports().map(|e| (e.name, e.va, e.kind)).collect();
    assert!(exports.contains(&("_main", Some(main.va), SymbolKind::Function)), "{exports:?}");
    assert!(exports.contains(&(
        "_exported_sum",
        Some(symbol_va(&image, "_exported_sum")),
        SymbolKind::Function
    )));
    assert!(exports.contains(&(
        "_exported_counter",
        Some(symbol_va(&image, "_exported_counter")),
        SymbolKind::Object
    )));
    assert!(exports.iter().all(|&(name, ..)| name != "_square"));

    // Segments: __PAGEZERO is not memory; __DATA_CONST is read-only after fixups.
    assert!(image.mapping_at(0x1000).is_none());
    assert_eq!(image.mapping_at(BASE).unwrap().perm, Perm::R.union(Perm::X));
    let got = image.mapping_at(stderr.slot).unwrap().perm;
    assert!(got.relro() && !got.writable());
    assert_eq!(image.mapping_at(table).unwrap().perm, Perm::R.union(Perm::W));
    assert_eq!(image.bytes_at(BASE, 4), Bytes::Mapped(&[0xcf, 0xfa, 0xed, 0xfe]));
    let kinds: Vec<_> = image.sections().map(|s| (s.name, s.kind)).collect();
    assert!(
        kinds.contains(&("__text", SectionKind::Code)) && kinds.contains(&("__stubs", SectionKind::Code))
    );
    assert!(
        kinds.contains(&("__cstring", SectionKind::ReadOnlyData))
            && kinds.contains(&("__data", SectionKind::Data))
    );

    // Function symbols are the only hints: zig writes an empty LC_FUNCTION_STARTS.
    assert!(image.function_hints().iter().all(|h| h.source == HintSource::Symbol));
    assert!(image.function_hints().iter().any(|h| h.start == main.va));
    assert!(image.debug_info().uuid.is_some());
    assert_eq!(image.tls(), None);
}

#[test]
fn fat_files_select_the_arm64_slice() {
    let thin = support::fixture("macho-arm64");
    let reference = Image::parse(thin.clone()).unwrap();
    let other = Macho { cpu: CPU_X86_64, ..Macho::new(0x100) }.build();
    for wide in [false, true] {
        let fat = synth::fat(&[(CPU_X86_64, &other), (CPU_ARM64, &thin)], wide);
        let image = Image::parse(fat).unwrap();
        assert_eq!(image.warnings(), []);
        let slice_off = 0x8000u64;
        // Addresses are unchanged; file offsets are offsets in the fat file.
        let shifted: Vec<_> = reference
            .mappings()
            .iter()
            .map(|m| fd_image::Mapping { file_off: m.file_off + slice_off, ..*m })
            .collect();
        assert_eq!(image.mappings(), shifted);
        assert_eq!(image.va_to_file_offset(BASE), Some(slice_off));
        assert_eq!(image.bytes_at(BASE, 4), Bytes::Mapped(&[0xcf, 0xfa, 0xed, 0xfe]));
        assert_eq!(image.symbols().collect::<Vec<_>>(), reference.symbols().collect::<Vec<_>>());
        assert_eq!(image.imports().collect::<Vec<_>>(), reference.imports().collect::<Vec<_>>());
        assert_eq!(image.exports().collect::<Vec<_>>(), reference.exports().collect::<Vec<_>>());
        assert_eq!(image.pointer_slots(), reference.pointer_slots());
        assert_eq!(image.entry_points(), reference.entry_points());
        assert_eq!(image.libraries().collect::<Vec<_>>(), reference.libraries().collect::<Vec<_>>());
        let text = image.section_by_name("__text").unwrap();
        assert_eq!(text.file_off, reference.section_by_name("__text").unwrap().file_off + slice_off);
    }
}

#[test]
fn unsupported_files_are_named() {
    let unsupported = |bytes: Vec<u8>| match Image::parse(bytes) {
        Err(LoadError::Unsupported { found }) => found,
        other => panic!("expected Unsupported, got {other:?}"),
    };
    let x86 = Macho { cpu: CPU_X86_64, ..Macho::new(0x100) }.build();
    assert_eq!(unsupported(x86.clone()), "Mach-O 64-bit for x86_64");
    assert_eq!(
        unsupported(synth::fat(&[(CPU_X86_64, &x86), (7, &x86)], false)),
        "fat Mach-O without an arm64 slice (x86_64, i386)"
    );
    assert_eq!(
        unsupported(Macho { filetype: 1, ..Macho::new(0x100) }.build()),
        "Mach-O arm64 relocatable object (MH_OBJECT), not a linked image"
    );
    let mut thirty_two = vec![0u8; 0x40];
    thirty_two[..8].copy_from_slice(&[0xce, 0xfa, 0xed, 0xfe, 12, 0, 0, 0]);
    assert_eq!(unsupported(thirty_two), "32-bit Mach-O (arm)");
    assert_eq!(unsupported(vec![0xfe, 0xed, 0xfa, 0xcf, 0, 0, 0, 0]), "big-endian Mach-O");
    // A Java class file shares the fat magic; its version field is not a slice count.
    assert!(unsupported(vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 0x34, 0, 0]).contains("Java class file"));
    // Other formats are named from their magic.
    assert_eq!(unsupported(b"!<arch>\nfoo.o/".to_vec()), "ar archive (static library)");
    assert_eq!(unsupported(Vec::new()), "empty file");
    assert_eq!(unsupported(vec![1, 2, 3, 4, 5]), "unknown format (magic 01 02 03 04)");

    let malformed = |bytes: Vec<u8>| match Image::parse(bytes) {
        Err(LoadError::Malformed { what, .. }) => what,
        other => panic!("expected Malformed, got {other:?}"),
    };
    assert_eq!(malformed(vec![0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]), "Mach-O header truncated");
    assert_eq!(malformed(Macho::new(0x100).build()), "no mapped segment");
    let mut bad_slice = synth::fat(&[(CPU_ARM64, &[0u8; 64])], false);
    assert_eq!(malformed(bad_slice.clone()), "fat slice is not a Mach-O");
    bad_slice.truncate(0x100);
    assert_eq!(malformed(bad_slice), "fat slice outside the file");
}

/// The segments every synthetic image shares: `__PAGEZERO`, `__TEXT` (with `__text` and two
/// stubs), `__DATA_CONST` (`__got`, `__mod_init_func`), `__DATA`, `__LINKEDIT`. 0x10000 bytes.
fn skeleton() -> Macho {
    let mut m = Macho::new(0x1_0000);
    m.segment("__PAGEZERO", 0, BASE, 0, 0, 0, 0, &[]);
    let text = [
        MachoSection {
            name: "__text",
            addr: BASE + 0x1000,
            size: 0x100,
            offset: 0x1000,
            flags: 0x8000_0400,
            reserved1: 0,
            reserved2: 0,
        },
        MachoSection {
            name: "__stubs",
            addr: BASE + 0x1100,
            size: 24,
            offset: 0x1100,
            flags: 0x8000_0408,
            reserved1: 0,
            reserved2: 12,
        },
        MachoSection {
            name: "__const",
            addr: BASE + 0x1200,
            size: 0x20,
            offset: 0x1200,
            flags: 0,
            reserved1: 0,
            reserved2: 0,
        },
    ];
    m.segment("__TEXT", BASE, 0x4000, 0, 0x4000, 5, 0, &text);
    let data_const = [
        MachoSection {
            name: "__got",
            addr: BASE + 0x4000,
            size: 16,
            offset: 0x4000,
            flags: 6,
            reserved1: 2,
            reserved2: 0,
        },
        MachoSection {
            name: "__mod_init_func",
            addr: BASE + 0x4010,
            size: 8,
            offset: 0x4010,
            flags: 9,
            reserved1: 0,
            reserved2: 0,
        },
    ];
    m.segment("__DATA_CONST", BASE + 0x4000, 0x4000, 0x4000, 0x4000, 3, 0x10, &data_const);
    let data = [MachoSection {
        name: "__data",
        addr: BASE + 0x8000,
        size: 0x100,
        offset: 0x8000,
        flags: 0,
        reserved1: 0,
        reserved2: 0,
    }];
    m.segment("__DATA", BASE + 0x8000, 0x4000, 0x8000, 0x4000, 3, 0, &data);
    m.segment("__LINKEDIT", BASE + 0xc000, 0x4000, 0xc000, 0x4000, 1, 0, &[]);
    m.dylib("/usr/lib/libSystem.B.dylib").dylib("/usr/lib/libc++.1.dylib");
    // Two stubs: adrp x16, GOT page; ldr x16, [x16, #slot]; br x16.
    let mut stubs = synth::Bytes::new();
    for slot in 0..2u32 {
        stubs.u32(0x9000_0010 | 3 << 29).u32(0xf940_0210 | slot << 10).u32(0xd61f_0200);
    }
    m.content(0x1100, stubs.0);
    // Symbols: two defined functions, two imports, a data symbol, a debug entry, a constant.
    let mut strings = synth::Bytes::new();
    strings.u8(0);
    let mut symbols = synth::Bytes::new();
    let table: [(&str, u8, u8, u16, u64); 7] = [
        ("_main", 0x0f, 1, 0, BASE + 0x1000),
        ("_helper", 0x0e, 1, 0, BASE + 0x1020),
        ("_puts", 0x01, 0, 1 << 8, 0),
        ("_optional", 0x01, 0, 2 << 8 | 0x40, 0),
        ("_data_sym", 0x0f, 4, 0, BASE + 0x8000),
        ("stab", 0x24, 1, 0, BASE + 0x1000),
        ("_constant", 0x03, 0, 0, 42),
    ];
    for (name, kind, sect, desc, value) in table {
        symbols.u32(strings.len() as u32).u8(kind).u8(sect).u16(desc).u64(value);
        strings.cstr(name);
    }
    let mut symtab = synth::Bytes::new();
    symtab.u32(0xc400).u32(table.len() as u32).u32(0xc600).u32(strings.len() as u32);
    m.command(0x2, &symtab.0).content(0xc400, symbols.0).content(0xc600, strings.0);
    // Indirect symbols: the two stubs, then the two GOT entries.
    let mut indirect = synth::Bytes::new();
    indirect.u32(2).u32(3).u32(2).u32(3);
    let mut dysymtab = synth::Bytes::new();
    dysymtab.pad_to(48).u32(0xc500).u32(4).pad_to(72);
    m.command(0xb, &dysymtab.0).content(0xc500, indirect.0);
    m
}

const BIND: u64 = 1 << 63;

/// A `DYLD_CHAINED_PTR_64_OFFSET` rebase entry.
fn rebase64(target: u64, high8: u64, next: u64) -> u64 {
    target | high8 << 36 | next << 51
}

fn chained_image() -> Macho {
    let mut m = skeleton();
    let mut fixups = synth::Bytes::new();
    // Header: version, starts, imports, symbols offsets; 2 imports of format 1; names uncompressed.
    fixups.u32(0).u32(0x20).u32(0x80).u32(0xa0).u32(2).u32(1).u32(0).pad_to(0x20);
    // dyld_chained_starts_in_image: one entry per segment, 0 for segments without fixups.
    fixups.u32(5).u32(0).u32(0).u32(0x18).u32(0x30).u32(0);
    // __DATA_CONST: 16K pages, DYLD_CHAINED_PTR_64_OFFSET, first fixup at offset 0 of page 0.
    fixups.u32(24).u16(0x4000).u16(6).u64(0x4000).u32(0).u16(1).u16(0);
    // __DATA: two pages, the first chain starts at 8, the second page has none.
    fixups.u32(26).u16(0x4000).u16(6).u64(0x8000).u32(0).u16(2).u16(8).u16(0xffff).pad_to(0x80);
    // Imports: lib_ordinal:8, weak:1, name_offset:23.
    fixups.u32(1 | 1 << 9).u32(2 | 1 << 8 | 8 << 9).pad_to(0xa0);
    fixups.u8(0).cstr("_puts").pad_to(0xa8).cstr("_optional");
    m.linkedit(0x8000_0034, 0xc000, fixups.0);

    // __got: two binds, then __mod_init_func: a rebase. `next` counts 4-byte strides.
    let mut got = synth::Bytes::new();
    got.u64(BIND | 2 << 51).u64(BIND | 1 | 2 << 51).u64(rebase64(0x1020, 0, 0));
    m.content(0x4000, got.0);
    let mut data = synth::Bytes::new();
    data.u64(0x0102_0304_0506_0708); // not a fixup
    data.u64(rebase64(0x1000, 0, 2)).u64(rebase64(0x1030, 0xff, 2));
    data.u64(BIND | 4 << 24); // _puts + 4, end of chain
    data.u64(0x1122_3344_5566_7788); // not a fixup
    m.content(0x8000, data.0);

    let mut main = synth::Bytes::new();
    main.u64(0x1000).u64(0);
    m.command(0x8000_0028, &main.0);
    let mut starts = Vec::new();
    for delta in [0x1000u64, 0x20, 0x30, 0, 0x99] {
        starts.extend(uleb(delta));
    }
    m.linkedit(0x26, 0xc800, starts);
    let mut dice = synth::Bytes::new();
    dice.u32(0x1080).u16(0x10).u16(4).u32(0x1090).u16(8).u16(1).u32(0x8000).u16(8).u16(1);
    m.linkedit(0x29, 0xc900, dice.0);
    m.command(0x1b, &[0xab; 16]);
    m
}

#[test]
fn chained_fixups() {
    let image = Image::parse(chained_image().build()).unwrap();
    assert_eq!(image.warnings(), []);

    let imports: Vec<_> = image
        .imports()
        .map(|i| (i.name, i.library, i.slot - BASE, i.stub.map(|s| s - BASE), i.weak, i.addend))
        .collect();
    assert_eq!(
        imports,
        [
            ("_puts", "/usr/lib/libSystem.B.dylib", 0x4000, Some(0x1100), false, 0),
            ("_optional", "/usr/lib/libc++.1.dylib", 0x4008, Some(0x110c), true, 0),
            ("_puts", "/usr/lib/libSystem.B.dylib", 0x8018, None, false, 4),
        ]
    );
    assert_eq!(image.import_by_stub(BASE + 0x110c).map(|i| i.name), Some("_optional"));

    // Rebases: the target is decoded from the chain entry, including the split-off top byte.
    let slots: Vec<_> = image.pointer_slots().iter().map(|p| (p.slot - BASE, p.target)).collect();
    assert_eq!(
        slots,
        [(0x4010, BASE + 0x1020), (0x8008, BASE + 0x1000), (0x8010, (BASE + 0x1030) | 0xff << 56)]
    );
    assert_eq!(image.read_pointer(BASE + 0x8008), Some(BASE + 0x1000), "the resolved target");
    assert_ne!(image.read_u64(BASE + 0x8008), Some(BASE + 0x1000), "not the raw chain bits");
    assert_eq!(image.read_pointer(BASE + 0x8018), None, "a bind has no static value");
    assert_eq!(image.read_pointer(BASE + 0x4000), None);
    assert_eq!(image.read_pointer(BASE + 0x8020), Some(0x1122_3344_5566_7788), "plain data reads raw");
    assert_eq!(image.read_pointer(BASE + 0x8000), Some(0x0102_0304_0506_0708));
    assert!(image.is_pointer_slot(BASE + 0x8010) && !image.is_pointer_slot(BASE + 0x8018));

    // The initialiser pointer is a chained rebase too.
    let entries: Vec<_> = image.entry_points().iter().map(|e| (e.va - BASE, e.kind)).collect();
    assert_eq!(entries, [(0x1000, EntryKind::Main), (0x1020, EntryKind::InitArray)]);

    // LC_FUNCTION_STARTS: deltas from the image base, ended by a zero.
    let starts: Vec<_> = image
        .function_hints()
        .iter()
        .filter(|h| h.source == HintSource::FunctionStarts)
        .map(|h| (h.start - BASE, h.end()))
        .collect();
    assert_eq!(starts, [(0x1000, None), (0x1020, None), (0x1050, None)]);
    let symbols: Vec<_> = image
        .function_hints()
        .iter()
        .filter(|h| h.source == HintSource::Symbol)
        .map(|h| h.start - BASE)
        .collect();
    assert_eq!(symbols, [0x1000, 0x1020]);

    // LC_DATA_IN_CODE: only ranges in executable memory are kept.
    let data: Vec<_> = image.data_ranges().iter().map(|r| (r.va - BASE, r.size, r.kind)).collect();
    assert_eq!(data, [(0x1080, 0x10, DataKind::JumpTable32), (0x1090, 8, DataKind::Data)]);

    // Without an export trie the external defined symbols are the exports.
    let exports: Vec<_> = image.exports().map(|e| (e.name, e.va.map(|va| va - BASE), e.kind)).collect();
    assert_eq!(
        exports,
        [("_main", Some(0x1000), SymbolKind::Function), ("_data_sym", Some(0x8000), SymbolKind::Object)]
    );
    let symbols: Vec<_> = image.symbols().map(|s| (s.name, s.binding)).collect();
    assert_eq!(
        symbols,
        [("_main", Binding::Global), ("_helper", Binding::Local), ("_data_sym", Binding::Global)]
    );
    assert_eq!(image.debug_info().uuid, Some([0xab; 16]));
    assert!(image.mapping_at(BASE + 0x4000).unwrap().perm.relro());
}

#[test]
fn chained_fixup_damage_is_contained() {
    let good = chained_image().build();
    // A bind ordinal past the import table.
    let mut bytes = good.clone();
    bytes[0x4000..0x4008].copy_from_slice(&(BIND | 77 | 2 << 51).to_le_bytes());
    let image = Image::parse(bytes).unwrap();
    assert!(image.warnings().iter().any(|w| w.table == Table::Imports));
    assert_eq!(
        image.imports().filter(|i| i.name == "_optional").count(),
        1,
        "the rest of the chain is still walked"
    );
    // An unknown pointer format: no fixups, but the image and its symbols load.
    let mut bytes = good.clone();
    bytes[0xc000 + 0x38 + 6] = 99;
    let image = Image::parse(bytes).unwrap();
    assert!(image.warnings().iter().any(|w| w.table == Table::Relocations));
    assert_eq!(image.symbols().len(), 3);
    assert_eq!(image.entry(), Some(BASE + 0x1000));
    // A segment whose fixups lie outside the image: the segments before it keep theirs.
    let mut bytes = good.clone();
    bytes[0xc058..0xc060].copy_from_slice(&0x2_0000u64.to_le_bytes());
    let image = Image::parse(bytes).unwrap();
    assert!(image.warnings().iter().any(|w| w.table == Table::Relocations));
    assert_eq!(image.pointer_slots().iter().map(|p| p.slot - BASE).collect::<Vec<_>>(), [0x4010]);
    assert_eq!(image.imports().len(), 2);
    // A chain whose links lead into unrelated memory ends at the first unreadable entry or at
    // the fixup budget, whichever comes first.
    let mut bytes = good.clone();
    bytes[0x8018..0x8020].copy_from_slice(&rebase64(0x1000, 0, 0xfff).to_le_bytes());
    let image = Image::parse(bytes).unwrap();
    assert_eq!(image.pointer_slot(BASE + 0x8008), Some(BASE + 0x1000));
    // The file cut inside __DATA: the fixup table (in __LINKEDIT) is gone with it.
    let image = Image::parse(good[..0x9000].to_vec()).unwrap();
    assert!(image.warnings().iter().any(|w| w.table == Table::Relocations));
    assert_eq!(image.pointer_slots(), []);
    assert_eq!(image.bytes_at(BASE + 0x9000, 8), Bytes::Truncated);
}

fn opcode_image() -> Macho {
    let mut m = skeleton();
    let mut rebase = synth::Bytes::new();
    // Type pointer; segment 3 (__DATA) + 0x20; 2 rebases; skip one word; 2 rebases 16 apart;
    // one rebase then skip 0x10; one last rebase.
    rebase.u8(0x11).u8(0x23).bytes(&uleb(0x20)).u8(0x52).u8(0x41);
    rebase
        .u8(0x80)
        .bytes(&uleb(2))
        .bytes(&uleb(8))
        .u8(0x70)
        .bytes(&uleb(0x10))
        .u8(0x60)
        .bytes(&uleb(1))
        .u8(0);
    let mut bind = synth::Bytes::new();
    bind.u8(0x11).u8(0x40).cstr("_puts").u8(0x51).u8(0x72).bytes(&uleb(0)).u8(0x90);
    // Flat-namespace lookup (special ordinal -2), weak import, then skip one word.
    bind.u8(0x3e).u8(0x41).cstr("_flat").u8(0xa0).bytes(&uleb(8));
    // Library 2 by ULEB, addend 16, bind and skip one more word.
    bind.u8(0x20).bytes(&uleb(2)).u8(0x40).cstr("_cxx").u8(0x60).u8(0x10).u8(0xb1);
    // Addend back to 0; two consecutive binds.
    bind.u8(0x60).u8(0).u8(0xc0).bytes(&uleb(2)).bytes(&uleb(0)).u8(0);
    let mut lazy = synth::Bytes::new();
    // Each lazy entry is a complete little program ended by DONE.
    lazy.u8(0x73).bytes(&uleb(0)).u8(0x11).u8(0x40).cstr("_lazy1").u8(0x90).u8(0);
    lazy.u8(0x73).bytes(&uleb(8)).u8(0x11).u8(0x40).cstr("_lazy2").u8(0x90).u8(0).u8(0).u8(0);
    // Export trie: "_" -> { "main" (regular), "data" (regular) -> "_copy" (re-export of _orig) }.
    let mut trie = synth::Bytes::new();
    trie.u8(0).u8(1).cstr("_").u8(5);
    trie.u8(0).u8(2).cstr("main").u8(19).cstr("data").u8(24);
    trie.u8(3).u8(0).bytes(&uleb(0x1000)).u8(0);
    trie.u8(4).u8(0).bytes(&uleb(0x8000)).u8(1).cstr("_copy").u8(37);
    trie.u8(8).u8(8).u8(1).cstr("_orig").u8(0);

    let mut info = synth::Bytes::new();
    let blobs =
        [(0xc000u32, rebase.0), (0xc040, bind.0), (0, Vec::new()), (0xc080, lazy.0), (0xc0c0, trie.0)];
    for (offset, blob) in &blobs {
        info.u32(*offset).u32(blob.len() as u32);
    }
    m.command(0x8000_0022, &info.0);
    for (offset, blob) in blobs {
        m.content(offset as usize, blob);
    }
    // The rebased words hold their targets.
    let mut data = synth::Bytes::new();
    for word in 0..0x20u64 {
        data.u64(BASE + 0x1000 + word);
    }
    m.content(0x8000, data.0);
    // LC_UNIXTHREAD: flavour, count, then x0..x28, fp, lr, sp, pc.
    let mut thread = synth::Bytes::new();
    thread.u32(6).u32(68).pad_to(8 + 32 * 8).u64(BASE + 0x1040).u32(0).u32(0);
    m.command(0x5, &thread.0);
    m
}

#[test]
fn dyld_info_opcode_streams_and_export_trie() {
    let image = Image::parse(opcode_image().build()).unwrap();
    assert_eq!(image.warnings(), []);

    let slots: Vec<_> = image.pointer_slots().iter().map(|p| (p.slot - BASE, p.target - BASE)).collect();
    let expected: Vec<_> =
        [0x20u64, 0x28, 0x38, 0x48, 0x58, 0x70].iter().map(|&off| (0x8000 + off, 0x1000 + off / 8)).collect();
    assert_eq!(slots, expected);

    let imports: Vec<_> =
        image.imports().map(|i| (i.name, i.library, i.slot - BASE, i.weak, i.addend)).collect();
    let (system, cxx) = ("/usr/lib/libSystem.B.dylib", "/usr/lib/libc++.1.dylib");
    assert_eq!(
        imports,
        [
            ("_puts", system, 0x4000, false, 0),
            ("_flat", "", 0x4008, true, 0),
            ("_cxx", cxx, 0x4018, false, 16),
            ("_cxx", cxx, 0x4028, false, 0),
            ("_cxx", cxx, 0x4030, false, 0),
            ("_lazy1", system, 0x8000, false, 0),
            ("_lazy2", system, 0x8008, false, 0),
        ]
    );
    // Stub 0 loads from the slot bound to _puts. Stub 1 loads from 0x4008, bound to _flat, although
    // the indirect symbol table calls it _optional: the code decides.
    let stubs: Vec<_> = image.import_stubs().map(|(stub, import)| (stub - BASE, import.name)).collect();
    assert_eq!(stubs, [(0x1100, "_puts"), (0x110c, "_flat")]);

    let exports: Vec<_> =
        image.exports().map(|e| (e.name, e.va.map(|va| va - BASE), e.forwarder, e.kind)).collect();
    assert_eq!(
        exports,
        [
            ("_main", Some(0x1000), None, SymbolKind::Function),
            ("_data", Some(0x8000), None, SymbolKind::Object),
            ("_data_copy", None, Some("_orig"), SymbolKind::Other),
        ]
    );
    assert_eq!(image.entry(), Some(BASE + 0x1040), "LC_UNIXTHREAD program counter");
}

#[test]
fn opcode_stream_damage_is_contained() {
    let good = opcode_image().build();
    let reference = Image::parse(good.clone()).unwrap();
    let with = |offset: usize, bytes: &[u8]| {
        let mut file = good.clone();
        file[offset..offset + bytes.len()].copy_from_slice(bytes);
        Image::parse(file).expect("still loads")
    };
    // A rebase count far larger than the segment: the stream stops at the segment end.
    let image = with(0xc000 + 4, &[0x60, 0xff, 0xff, 0xff, 0xff, 0x0f]);
    assert!(image.warnings().iter().any(|w| w.table == Table::Relocations), "{:?}", image.warnings());
    assert!(image.pointer_slots().len() < 0x4000 / 8 + 8);
    assert_eq!(image.imports().len(), reference.imports().len());
    // A skipping rebase that never advances (skip = -8) is cut off by the fixup budget.
    let stuck = [
        0x80u8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f, 0xf8, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0x01,
    ];
    let image = with(0xc000 + 4, &stuck);
    assert!(image.warnings().iter().any(|w| w.table == Table::Relocations));
    // An unknown bind opcode and a segment index out of range.
    let image = with(0xc040, &[0xe0]);
    assert!(image.warnings().iter().any(|w| w.table == Table::Imports));
    assert_eq!(image.exports().len(), 3);
    let image = with(0xc040 + 9, &[0x7f]);
    assert!(image.warnings().iter().any(|w| w.table == Table::Imports));
    // An export trie whose child points back at the root.
    let image = with(0xc0c0 + 4, &[0]);
    assert!(image.warnings().iter().any(|w| w.table == Table::Exports));
    assert_eq!(image.symbols().len(), reference.symbols().len());
}
