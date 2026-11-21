//! ELF loading, on fixtures built from `tests/fixtures/elf.c` with the host compiler.
//!
//! Every variant is cross-checked against binutils (sections, symbols, relocations, PLT stubs,
//! FDEs) and then asserted on for what the variant is about.

mod support;

use std::path::Path;

use fd_image::{
    Abi, Arch, Binding, EntryKind, Format, HintFlags, HintSource, Image, Perm, SectionKind, SymbolKind,
};
use support::{binutils, build_elf, derive, host_is_linux_x86_64};

fn load(path: &Path) -> Image {
    let image = Image::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(image.warnings(), [], "{}", path.display());
    assert_eq!((image.format(), image.arch(), image.abi()), (Format::Elf, Arch::X86_64, Abi::SysV));
    image
}

fn load_checked(path: &Path) -> Image {
    let image = load(path);
    let checked = binutils::check_elf(path, &image, true);
    println!("{}: {checked:?}", path.display());
    image
}

fn symbol_va(image: &Image, name: &str) -> u64 {
    image.symbols().find(|s| s.name == name).unwrap_or_else(|| panic!("no symbol {name}")).va
}

#[test]
fn pie_with_classic_plt() {
    if !host_is_linux_x86_64() {
        return;
    }
    let path = build_elf("pie", &["-pie", "-fPIE", "-fcf-protection=none", "-Wl,-z,lazy"]);
    let image = load_checked(&path);
    assert_eq!(image.image_base(), 0);

    // Symbols: kinds, bindings and sizes come from the symbol table.
    let main = image.symbol_at(symbol_va(&image, "main")).unwrap();
    assert_eq!((main.name, main.kind, main.binding), ("main", SymbolKind::Function, Binding::Global));
    assert!(main.size > 0);
    let square = image.symbols().find(|s| s.name == "square").unwrap();
    assert_eq!((square.kind, square.binding), (SymbolKind::Function, Binding::Local));
    let values = image.symbols().find(|s| s.name == "local_values").unwrap();
    assert_eq!((values.kind, values.size), (SymbolKind::Object, 16));
    let mut tls: Vec<_> = image.tls_symbols().map(|s| s.name).collect();
    tls.sort_unstable();
    tls.dedup();
    assert_eq!(tls, ["tls_counter", "tls_zero"]);

    // Imports: a PLT call has a slot and a stub whose bytes jump through the slot.
    let puts = image.imports().find(|i| i.name == "snprintf").expect("snprintf is imported");
    assert_eq!((puts.library, puts.weak, puts.data_copy), ("libc.so.6", false, false));
    assert!(puts.version.starts_with("GLIBC_"), "{}", puts.version);
    let stub = puts.stub.expect("a lazy PLT entry");
    assert_eq!(image.import_by_stub(stub).map(|i| i.name), Some("snprintf"));
    assert_eq!(image.import_by_slot(puts.slot).map(|i| i.name), Some("snprintf"));
    let code = image.bytes_from(stub).unwrap();
    assert_eq!(code[..2], [0xff, 0x25], "jmp [rip+disp32]");
    let disp = i32::from_le_bytes(code[2..6].try_into().unwrap());
    assert_eq!((stub + 6).wrapping_add(disp as u64), puts.slot);
    assert_eq!(image.section_at(stub).map(|s| s.name), Some(".plt"));
    // The weak undefined symbol is an import that may be absent.
    let hook = image.imports().find(|i| i.name == "optional_hook").expect("weak import");
    assert!(hook.weak);
    assert_eq!(hook.library, "");
    // `stdout` is data: copied into `.bss`, so its "slot" is the object itself.
    let stdout = image.imports().find(|i| i.name == "stdout").expect("stdout is imported");
    assert!(stdout.data_copy && stdout.stub.is_none());
    assert_eq!(image.section_at(stdout.slot).map(|s| s.name), Some(".bss"));
    // `__gmon_start__` is only tested for presence: a GOT slot without a stub.
    let gmon = image.imports().find(|i| i.name == "__gmon_start__").expect("__gmon_start__");
    assert!(gmon.weak && gmon.stub.is_none());
    assert_eq!(image.section_at(gmon.slot).map(|s| s.name), Some(".got"));
    // `__cxa_finalize` is called through `.plt.got`: a stub over a GOT slot.
    let finalize = image.imports().find(|i| i.name == "__cxa_finalize").expect("__cxa_finalize");
    assert_eq!(image.section_at(finalize.stub.expect("stub")).map(|s| s.name), Some(".plt.got"));
    assert_eq!(image.section_at(finalize.slot).map(|s| s.name), Some(".got"));

    // The function-pointer table is two relative relocations to the two local functions.
    let table = symbol_va(&image, "table");
    let targets: Vec<_> = image.pointer_slots_in(table..table + 16).iter().map(|p| p.target).collect();
    assert_eq!(targets, [symbol_va(&image, "square"), symbol_va(&image, "negate")]);
    assert_eq!(image.read_pointer(table), Some(symbol_va(&image, "square")));
    assert_eq!(image.read_pointer(table + 8), Some(symbol_va(&image, "negate")));
    assert!(!image.is_pointer_slot(table + 4));

    // Entry points: e_entry, DT_INIT/DT_FINI, and the constructor and destructor arrays.
    assert_eq!(image.entry(), Some(symbol_va(&image, "_start")));
    let entries = image.entry_points();
    assert_eq!(entries[0].kind, EntryKind::Main);
    let of_kind = |kind| entries.iter().filter(|e| e.kind == kind).map(|e| e.va).collect::<Vec<_>>();
    assert_eq!(of_kind(EntryKind::Init), [symbol_va(&image, "_init")]);
    assert_eq!(of_kind(EntryKind::Fini), [symbol_va(&image, "_fini")]);
    assert!(of_kind(EntryKind::InitArray).contains(&symbol_va(&image, "at_startup")));
    assert!(of_kind(EntryKind::FiniArray).contains(&symbol_va(&image, "at_exit_time")));

    // Hints: an FDE and a symbol per function; the cleanup function has an LSDA.
    let hints_at = |va| image.function_hints_in(va..va + 1);
    let cleanup = symbol_va(&image, "with_cleanup");
    let sources: Vec<_> = hints_at(cleanup).iter().map(|h| h.source).collect();
    assert_eq!(sources, [HintSource::EhFrame, HintSource::Symbol]);
    let fde = hints_at(cleanup)[0];
    assert!(fde.flags.contains(HintFlags::LSDA) && fde.is_function_start());
    let lsda = image.unwind_info(&fde).expect("unwind info").lsda;
    assert_eq!(image.section_at(lsda).map(|s| s.name), Some(".gcc_except_table"));
    assert_eq!(fde.end(), Some(cleanup + image.symbol_at(cleanup).unwrap().size));
    let plain = hints_at(symbol_va(&image, "square"))[0];
    assert_eq!((plain.source, plain.flags), (HintSource::EhFrame, HintFlags::NONE));
    assert!(image.unwind_info(&plain).is_none());
    // The FDE that covers the PLT is marked: it is not one function.
    let plt = image.section_by_name(".plt").unwrap();
    let plt_hint = hints_at(plt.va)[0];
    assert!(plt_hint.flags.contains(HintFlags::STUBS) && !plt_hint.is_function_start());
    assert!(image.function_hints().windows(2).all(|w| w[0].start <= w[1].start));
    assert!(image.function_hints().iter().all(|h| image.is_executable(h.start)));

    // TLS and debug pointers.
    let tls = image.tls().expect("PT_TLS");
    assert_eq!((tls.template_size, tls.mem_size, tls.index_va), (4, 8, None));
    assert_eq!(image.section_at(tls.template_va).map(|s| s.name), Some(".tdata"));
    assert_eq!(image.debug_info().build_id.map(<[u8]>::len), Some(20));
    assert!(!image.debug_info().has_dwarf);

    // Sections and mappings.
    let text = image.section_by_name(".text").unwrap();
    assert_eq!((text.kind, text.perm), (SectionKind::Code, Perm::R.union(Perm::X)));
    assert_eq!(image.section_by_name(".rodata").unwrap().kind, SectionKind::ReadOnlyData);
    assert_eq!(image.section_by_name(".data").unwrap().kind, SectionKind::Data);
    assert_eq!(image.section_by_name(".bss").unwrap().kind, SectionKind::Bss);
    assert_eq!(image.section_by_name(".tbss").unwrap().kind, SectionKind::Other);
    // `.tbss` shares its addresses with what follows the TLS template; lookups ignore it.
    let tbss = image.section_by_name(".tbss").unwrap();
    assert_ne!(image.section_at(tbss.va).map(|s| s.name), Some(".tbss"));
    // RELRO: the GOT of a PIE is read-only once relocated; `.data` stays writable.
    let got = image.mapping_at(gmon.slot).unwrap().perm;
    assert!(got.relro() && !got.writable(), "{got}");
    assert!(image.mapping_at(symbol_va(&image, "exported_global")).unwrap().perm.writable());
    let exec: Vec<_> = image.executable_ranges().collect();
    assert_eq!(exec.len(), 1);
    assert!(exec[0].va <= text.va && text.va + text.size <= exec[0].va + exec[0].bytes.len() as u64);
}

#[test]
fn ibt_plt_has_its_stubs_in_plt_sec() {
    if !host_is_linux_x86_64() {
        return;
    }
    let path = build_elf("ibt", &["-pie", "-fPIE", "-fcf-protection=full", "-Wl,-z,ibtplt", "-Wl,-z,lazy"]);
    let image = load_checked(&path);
    let import = image.imports().find(|i| i.name == "snprintf").unwrap();
    let stub = import.stub.expect("stub");
    assert_eq!(image.section_at(stub).map(|s| s.name), Some(".plt.sec"));
    assert_eq!(image.bytes_from(stub).unwrap()[..4], [0xf3, 0x0f, 0x1e, 0xfa], "endbr64 first");
    // The lazy-binding entries in `.plt` push an index and jump to PLT0; they are not stubs.
    let plt = image.section_by_name(".plt").unwrap();
    assert!(image.import_stubs().all(|(stub, _)| !plt.contains(stub)));
}

#[test]
fn no_plt_calls_go_through_the_got() {
    if !host_is_linux_x86_64() {
        return;
    }
    let path = build_elf("noplt", &["-pie", "-fPIE", "-fno-plt", "-Wl,-z,now"]);
    let image = load_checked(&path);
    let import = image.imports().find(|i| i.name == "snprintf").unwrap();
    assert_eq!(import.stub, None);
    assert_eq!(image.section_at(import.slot).map(|s| s.name), Some(".got"));
    assert_eq!(image.import_by_slot(import.slot).map(|i| i.name), Some("snprintf"));
}

#[test]
fn non_pie_executable_with_copy_relocation() {
    if !host_is_linux_x86_64() {
        return;
    }
    let path = build_elf("nopie", &["-no-pie", "-fno-pie", "-fcf-protection=none"]);
    let image = load_checked(&path);
    assert_eq!(image.image_base(), 0x40_0000);
    // `stdout` is copied into the image: the "slot" is the object itself.
    let stdout = image.imports().find(|i| i.name == "stdout").expect("stdout");
    assert!(stdout.data_copy);
    assert_eq!(image.section_at(stdout.slot).map(|s| s.kind), Some(SectionKind::Bss));
    // Without relocations the table holds plain pointers.
    let table = symbol_va(&image, "table");
    assert!(image.pointer_slots_in(table..table + 16).is_empty());
    assert_eq!(image.read_pointer(table), Some(symbol_va(&image, "square")));
    let init: Vec<_> =
        image.entry_points().iter().filter(|e| e.kind == EntryKind::InitArray).map(|e| e.va).collect();
    assert!(init.contains(&symbol_va(&image, "at_startup")));
}

#[test]
fn relr_relocations_are_pointer_slots() {
    if !host_is_linux_x86_64() {
        return;
    }
    let path = build_elf("relr", &["-pie", "-fPIE", "-Wl,-z,pack-relative-relocs"]);
    let image = load_checked(&path);
    assert!(image.section_by_name(".relr.dyn").is_some(), "the linker produced DT_RELR");
    let table = symbol_va(&image, "table");
    let targets: Vec<_> = image.pointer_slots_in(table..table + 16).iter().map(|p| p.target).collect();
    assert_eq!(targets, [symbol_va(&image, "square"), symbol_va(&image, "negate")]);
    let init: Vec<_> =
        image.entry_points().iter().filter(|e| e.kind == EntryKind::InitArray).map(|e| e.va).collect();
    assert!(init.contains(&symbol_va(&image, "at_startup")));
}

#[test]
fn shared_library_exports_and_local_plt_targets() {
    if !host_is_linux_x86_64() {
        return;
    }
    let path = build_elf("shared.so", &["-shared", "-fPIC", "-fcf-protection=none"]);
    let image = load_checked(&path);
    let exported: Vec<_> = image.exports().map(|e| e.name).collect();
    for name in ["exported_sum", "exported_global", "with_cleanup", "main"] {
        assert!(exported.contains(&name), "{name} is exported: {exported:?}");
    }
    assert!(!exported.contains(&"square"), "local symbols are not exported");
    let sum = image.exports().find(|e| e.name == "exported_sum").unwrap();
    assert_eq!(
        (sum.va, sum.kind, sum.forwarder),
        (Some(symbol_va(&image, "exported_sum")), SymbolKind::Function, None)
    );
    assert_eq!(image.exports().find(|e| e.name == "exported_global").unwrap().kind, SymbolKind::Object);
    // A call to an exported function of the library itself goes through the PLT: the import
    // names the local definition.
    let own = image.imports().find(|i| i.name == "exported_sum").expect("PLT entry for an own export");
    assert_eq!(own.defined_at, Some(symbol_va(&image, "exported_sum")));
    assert!(own.stub.is_some());
    assert_eq!(image.imports().find(|i| i.name == "snprintf").unwrap().defined_at, None);
}

#[test]
fn static_executable_has_ifunc_slots_and_no_imports() {
    if !host_is_linux_x86_64() {
        return;
    }
    let path = build_elf("static", &["-static", "-fcf-protection=none"]);
    let image = load(&path);
    let checked = binutils::check_elf(&path, &image, false);
    println!("{}: {checked:?}", path.display());
    assert_eq!(image.imports().len(), 0);
    assert_eq!(image.libraries().len(), 0);
    assert!(!image.ifunc_slots().is_empty(), "glibc selects string functions with IRELATIVE");
    for slot in image.ifunc_slots() {
        assert!(image.is_executable(slot.target));
        assert_eq!(image.read_pointer(slot.slot), None, "the resolver decides the value at run time");
        assert!(image.read_u64(slot.slot).is_some());
        let hints = image.function_hints_in(slot.target..slot.target + 1);
        assert!(hints.iter().any(|h| h.source == HintSource::IfuncResolver));
    }
    assert!(image.symbols().len() > 1000);
}

#[test]
fn stripped_and_sectionless_files_keep_what_the_loader_needs() {
    if !host_is_linux_x86_64() {
        return;
    }
    let full_path = build_elf("pie-for-strip", &["-pie", "-fPIE", "-fcf-protection=none", "-Wl,-z,lazy"]);
    let full = load(&full_path);
    let stripped_path = derive(&full_path, "stripped", "strip", &["--strip-all"]);
    let stripped = load_checked(&stripped_path);
    assert!(stripped.symbols().all(|s| s.source == fd_image::SymbolSource::ElfDynsym));
    let fdes = |image: &Image| {
        image
            .function_hints()
            .iter()
            .filter(|h| h.source == HintSource::EhFrame)
            .map(|h| (h.start, h.end))
            .collect::<Vec<_>>()
    };
    assert_eq!(fdes(&stripped), fdes(&full), "lesson 9: a stripped ELF still has its FDE ranges");

    // Remove the section header table altogether (e_shoff, e_shnum, e_shstrndx).
    let mut bytes = std::fs::read(&stripped_path).unwrap();
    bytes[40..48].fill(0);
    bytes[60..64].fill(0);
    let bare = Image::parse(bytes).unwrap();
    assert_eq!(bare.warnings(), []);
    assert_eq!(bare.sections().len(), 0);
    assert_eq!(bare.mappings(), stripped.mappings());
    let imports = |image: &Image| {
        image.imports().map(|i| (i.name.to_string(), i.slot, i.library.to_string())).collect::<Vec<_>>()
    };
    assert_eq!(imports(&bare), imports(&stripped));
    assert_eq!(bare.pointer_slots(), stripped.pointer_slots());
    assert_eq!(bare.entry_points(), stripped.entry_points());
    assert_eq!(fdes(&bare), fdes(&stripped), "found through PT_GNU_EH_FRAME");
    assert_eq!(bare.symbols().len(), stripped.symbols().len(), "dynamic symbols sized by the hash table");
    assert_eq!(bare.debug_info().build_id, stripped.debug_info().build_id, "found through PT_NOTE");
    // Only the PLT stubs need section names.
    assert_eq!(bare.import_stubs().count(), 0);
}

#[test]
fn an_image_can_be_shared_between_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Image>();
}
