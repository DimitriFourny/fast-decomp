//! MSVC shapes on a hand-built PE image (there is no MSVC compiler here): RTTI complete object
//! locators, hierarchy descriptors and base class arrays, a secondary vftable with an adjustor
//! thunk, a scalar deleting destructor calling a sized `operator delete`, constructors that
//! return `this`.

use fd_classes::{
    BuildOptions, ClassId, ClassIndex, DerivedName, Hierarchy, Input, MethodKind, StructorKind,
};
use fd_data::{View, Vtables};
use fd_image::Image;

const BASE: u64 = 0x1_4000_0000;
const TEXT: u32 = 0x1000;
const RDATA: u32 = 0x2000;
const RELOC: u32 = 0x3000;
const EDATA: u32 = 0x4000;

/// A tiny x86-64 assembler: bytes, labels, and 32-bit relative fixups.
#[derive(Default)]
struct Code {
    bytes: Vec<u8>,
    labels: Vec<(&'static str, u32)>,
    /// (offset of the rel32, label, RVA base of the section the label is in).
    fixups: Vec<(usize, &'static str)>,
}

impl Code {
    fn label(&mut self, name: &'static str) {
        self.labels.push((name, TEXT + self.bytes.len() as u32));
    }
    fn raw(&mut self, b: &[u8]) {
        self.bytes.extend_from_slice(b);
    }
    /// An instruction ending in a rel32 to `target` (a code label or a data RVA by name).
    fn rel(&mut self, opcode: &[u8], target: &'static str) {
        self.raw(opcode);
        self.fixups.push((self.bytes.len(), target));
        self.raw(&[0; 4]);
    }
    fn align(&mut self) {
        while !self.bytes.len().is_multiple_of(16) {
            self.bytes.push(0xcc);
        }
    }
}

/// Read-only data: bytes, labels, pointer words (to relocate), 32-bit RVA fields.
#[derive(Default)]
struct Data {
    bytes: Vec<u8>,
    labels: Vec<(&'static str, u32)>,
    pointers: Vec<(usize, &'static str)>,
    rvas: Vec<(usize, &'static str)>,
}

impl Data {
    fn label(&mut self, name: &'static str) {
        while !self.bytes.len().is_multiple_of(8) {
            self.bytes.push(0);
        }
        self.labels.push((name, RDATA + self.bytes.len() as u32));
    }
    fn u32(&mut self, v: u32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }
    fn rva(&mut self, target: &'static str) {
        self.rvas.push((self.bytes.len(), target));
        self.u32(0);
    }
    fn pointer(&mut self, target: &'static str) {
        self.pointers.push((self.bytes.len(), target));
        self.bytes.extend_from_slice(&[0; 8]);
    }
    /// A type descriptor: vptr (none), spare, decorated name.
    fn type_descriptor(&mut self, label: &'static str, name: &str) {
        self.label(label);
        self.bytes.extend_from_slice(&[0; 16]);
        self.bytes.extend_from_slice(name.as_bytes());
        self.bytes.push(0);
    }
}

/// The image; without `rtti`, as `/GR-` builds it: no type descriptors, no locators, the
/// vftables back to back.
fn build_image_with(rtti: bool) -> Vec<u8> {
    build_image_full(rtti, false)
}

/// [`build_image_with`]; with `array`, `main` also takes the address of an array of two
/// function pointers placed right behind the last vftable.
fn build_image_full(rtti: bool, array: bool) -> Vec<u8> {
    let mut c = Code::default();
    // main: constructs the three classes.
    c.label("main");
    c.raw(&[0x48, 0x83, 0xec, 0x28]);
    c.rel(&[0xe8], "base_ctor");
    c.rel(&[0xe8], "derived_ctor");
    c.rel(&[0xe8], "multi_ctor");
    // (Calls the override the adjustor thunk forwards to: a function of its own.)
    c.rel(&[0xe8], "multi_i2f");
    if array {
        // lea rax, [callbacks]
        c.rel(&[0x48, 0x8d, 0x05], "callbacks");
    }
    c.raw(&[0x48, 0x83, 0xc4, 0x28, 0xc3]);
    c.align();
    // Base::Base: lea rax, [vft]; mov [rcx], rax; mov rax, rcx; ret.
    c.label("base_ctor");
    c.rel(&[0x48, 0x8d, 0x05], "base_vft");
    c.raw(&[0x48, 0x89, 0x01, 0x48, 0x89, 0xc8, 0xc3]);
    c.align();
    // Derived::Derived: push rbx; sub rsp, 32; mov rbx, rcx; call Base::Base; lea rax, [vft];
    // mov [rbx], rax; mov rax, rbx; add rsp, 32; pop rbx; ret.
    c.label("derived_ctor");
    c.raw(&[0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcb]);
    c.rel(&[0xe8], "base_ctor");
    c.rel(&[0x48, 0x8d, 0x05], "derived_vft");
    c.raw(&[0x48, 0x89, 0x03, 0x48, 0x89, 0xd8, 0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
    c.align();
    // Multi::Multi: Base::Base on this, then both vftables.
    c.label("multi_ctor");
    c.raw(&[0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcb]);
    c.rel(&[0xe8], "base_ctor");
    c.rel(&[0x48, 0x8d, 0x05], "multi_vft");
    c.raw(&[0x48, 0x89, 0x03]);
    c.rel(&[0x48, 0x8d, 0x05], "multi_i2_vft");
    c.raw(&[0x48, 0x89, 0x43, 0x08]); // mov [rbx+8], rax
    c.raw(&[0x48, 0x89, 0xd8, 0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
    c.align();
    // Scalar deleting destructors: push rbx; sub rsp, 32; mov rbx, rcx; lea rax, [vft];
    // mov [rcx], rax; test dl, 1; je +N; mov edx, SIZE; mov rcx, rbx; call delete; mov rax,
    // rbx; add rsp, 32; pop rbx; ret.
    for (label, vft, size) in
        [("base_sdd", "base_vft", 16u32), ("derived_sdd", "derived_vft", 24), ("multi_sdd", "multi_vft", 32)]
    {
        c.label(label);
        c.raw(&[0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xcb]);
        c.rel(&[0x48, 0x8d, 0x05], vft);
        c.raw(&[0x48, 0x89, 0x01, 0xf6, 0xc2, 0x01, 0x74, 0x0d, 0xba]);
        c.raw(&size.to_le_bytes());
        c.raw(&[0x48, 0x89, 0xd9]);
        c.rel(&[0xe8], "delete");
        c.raw(&[0x48, 0x89, 0xd8, 0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
        c.align();
    }
    // Virtual functions: mov eax, N; ret.
    for (k, label) in ["base_f", "base_g", "derived_f", "multi_i2f", "i2_f"].into_iter().enumerate() {
        c.label(label);
        c.raw(&[0xb8, 0x10 + k as u8, 0, 0, 0, 0xc3]);
        c.align();
    }
    // The adjustor thunk: sub rcx, 8; jmp Multi's override.
    c.label("multi_i2f_thunk");
    c.raw(&[0x48, 0x83, 0xe9, 0x08]);
    c.rel(&[0xe9], "multi_i2f");
    c.align();
    // operator delete(void*, size_t): exported under its decorated name; ret.
    c.label("delete");
    c.raw(&[0xc3]);
    c.align();

    let mut d = Data::default();
    if rtti {
        write_rtti(&mut d);
    }
    // vftables: the locator, then the entries.
    // The label names the address point; the locator's pointer is just before it.
    let vft = |d: &mut Data, label: &'static str, col: &'static str, entries: &[&'static str]| {
        while !d.bytes.len().is_multiple_of(8) {
            d.bytes.push(0);
        }
        if rtti {
            d.pointer(col);
        }
        d.labels.push((label, RDATA + d.bytes.len() as u32));
        for &e in entries {
            d.pointer(e);
        }
    };
    vft(&mut d, "base_vft", "col_base", &["base_sdd", "base_f", "base_g"]);
    vft(&mut d, "derived_vft", "col_derived", &["derived_sdd", "derived_f", "base_g"]);
    vft(&mut d, "multi_vft", "col_multi", &["multi_sdd", "base_f", "base_g"]);
    vft(&mut d, "multi_i2_vft", "col_multi_i2", &["multi_i2f_thunk"]);
    if array {
        d.labels.push(("callbacks", RDATA + d.bytes.len() as u32));
        d.pointer("i2_f");
        d.pointer("base_f");
    }
    finish(c, d)
}

fn build_image() -> Vec<u8> {
    build_image_with(true)
}

/// Type descriptors, base class descriptors and arrays, hierarchy descriptors, locators.
fn write_rtti(d: &mut Data) {
    for (label, name) in [
        ("td_base", ".?AVBase@@"),
        ("td_derived", ".?AVDerived@@"),
        ("td_i2", ".?AVI2@@"),
        ("td_multi", ".?AVMulti@@"),
    ] {
        d.type_descriptor(label, name);
    }
    // Base class descriptors: {td, contained, mdisp, pdisp, vdisp, attributes (has chd), chd}.
    let bcd = |d: &mut Data,
               label: &'static str,
               td: &'static str,
               contained: u32,
               mdisp: u32,
               chd: &'static str| {
        d.label(label);
        d.rva(td);
        d.u32(contained);
        d.u32(mdisp);
        d.u32(u32::MAX);
        d.u32(0);
        d.u32(0x40);
        d.rva(chd);
    };
    bcd(d, "bcd_base", "td_base", 0, 0, "chd_base");
    bcd(d, "bcd_derived", "td_derived", 1, 0, "chd_derived");
    bcd(d, "bcd_i2", "td_i2", 0, 8, "chd_i2");
    bcd(d, "bcd_i2_self", "td_i2", 0, 0, "chd_i2");
    bcd(d, "bcd_multi", "td_multi", 2, 0, "chd_multi");
    // Base class arrays and hierarchy descriptors {0, attributes, count, array}.
    let chd = |d: &mut Data,
               label: &'static str,
               array: &'static str,
               entries: &[&'static str],
               attributes: u32| {
        d.label(array);
        for &e in entries {
            d.rva(e);
        }
        d.label(label);
        d.u32(0);
        d.u32(attributes);
        d.u32(entries.len() as u32);
        d.rva(array);
    };
    chd(d, "chd_base", "bca_base", &["bcd_base"], 0);
    chd(d, "chd_derived", "bca_derived", &["bcd_derived", "bcd_base"], 0);
    chd(d, "chd_i2", "bca_i2", &["bcd_i2_self"], 0);
    chd(d, "chd_multi", "bca_multi", &["bcd_multi", "bcd_base", "bcd_i2"], 1);
    // Complete object locators {1, offset, 0, td, chd, self}.
    let col = |d: &mut Data, label: &'static str, offset: u32, td: &'static str, chd: &'static str| {
        d.label(label);
        d.u32(1);
        d.u32(offset);
        d.u32(0);
        d.rva(td);
        d.rva(chd);
        d.rva(label);
    };
    col(d, "col_base", 0, "td_base", "chd_base");
    col(d, "col_derived", 0, "td_derived", "chd_derived");
    col(d, "col_multi", 0, "td_multi", "chd_multi");
    col(d, "col_multi_i2", 8, "td_multi", "chd_multi");
}

/// Resolves the labels and writes the image.
fn finish(mut c: Code, mut d: Data) -> Vec<u8> {
    let find = |name: &str| -> u32 {
        c.labels.iter().chain(&d.labels).find(|l| l.0 == name).unwrap_or_else(|| panic!("label {name}")).1
    };
    for &(at, target) in &c.fixups {
        let next = TEXT + at as u32 + 4;
        let rel = find(target).wrapping_sub(next);
        c.bytes[at..at + 4].copy_from_slice(&rel.to_le_bytes());
    }
    for &(at, target) in &d.rvas {
        d.bytes[at..at + 4].copy_from_slice(&find(target).to_le_bytes());
    }
    for &(at, target) in &d.pointers {
        d.bytes[at..at + 8].copy_from_slice(&(BASE + u64::from(find(target))).to_le_bytes());
    }
    // Base relocations: one DIR64 block for the pointers of .rdata.
    let mut reloc = Vec::new();
    reloc.extend_from_slice(&RDATA.to_le_bytes());
    let entries: Vec<u16> = d.pointers.iter().map(|&(at, _)| (0xa << 12) | at as u16).collect();
    let block = 8 + 2 * entries.len() + (entries.len() % 2) * 2;
    reloc.extend_from_slice(&(block as u32).to_le_bytes());
    for e in &entries {
        reloc.extend_from_slice(&e.to_le_bytes());
    }
    if entries.len() % 2 == 1 {
        reloc.extend_from_slice(&[0, 0]);
    }
    // The export directory: one name, `operator delete(void*, size_t)`.
    let name = b"??3@YAXPEAX_K@Z\0";
    let dll = b"fixture.exe\0";
    let mut edata = vec![0u8; 40];
    let functions_rva = EDATA + 40;
    let names_rva = functions_rva + 4;
    let ordinals_rva = names_rva + 4;
    let name_rva = ordinals_rva + 2;
    let dll_rva = name_rva + name.len() as u32;
    let put = |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut edata, 12, dll_rva);
    put(&mut edata, 16, 1); // ordinal base
    put(&mut edata, 20, 1); // functions
    put(&mut edata, 24, 1); // names
    put(&mut edata, 28, functions_rva);
    put(&mut edata, 32, names_rva);
    put(&mut edata, 36, ordinals_rva);
    edata.extend_from_slice(&find("delete").to_le_bytes());
    edata.extend_from_slice(&name_rva.to_le_bytes());
    edata.extend_from_slice(&0u16.to_le_bytes());
    edata.extend_from_slice(name);
    edata.extend_from_slice(dll);

    pe(&c.bytes, &d.bytes, &reloc, &edata, find("main"))
}

/// A PE32+ x86-64 image with .text, .rdata, .reloc and .edata at fixed RVAs.
fn pe(text: &[u8], rdata: &[u8], reloc: &[u8], edata: &[u8], entry: u32) -> Vec<u8> {
    let sections: [(&[u8; 8], u32, &[u8], u32); 4] = [
        (b".text\0\0\0", TEXT, text, 0x6000_0020),
        (b".rdata\0\0", RDATA, rdata, 0x4000_0040),
        (b".reloc\0\0", RELOC, reloc, 0x4200_0040),
        (b".edata\0\0", EDATA, edata, 0x4000_0040),
    ];
    let mut out = vec![0u8; 0x400];
    out[0..2].copy_from_slice(b"MZ");
    out[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    let mut h = Vec::new();
    h.extend_from_slice(b"PE\0\0");
    h.extend_from_slice(&0x8664u16.to_le_bytes());
    h.extend_from_slice(&(sections.len() as u16).to_le_bytes());
    h.extend_from_slice(&[0; 12]);
    h.extend_from_slice(&240u16.to_le_bytes());
    h.extend_from_slice(&0x0022u16.to_le_bytes());
    // Optional header.
    h.extend_from_slice(&0x20bu16.to_le_bytes());
    h.extend_from_slice(&[14, 0]);
    h.extend_from_slice(&0x1000u32.to_le_bytes()); // size of code
    h.extend_from_slice(&0x3000u32.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(&entry.to_le_bytes());
    h.extend_from_slice(&TEXT.to_le_bytes());
    h.extend_from_slice(&BASE.to_le_bytes());
    h.extend_from_slice(&0x1000u32.to_le_bytes()); // section alignment
    h.extend_from_slice(&0x200u32.to_le_bytes()); // file alignment
    h.extend_from_slice(&[6, 0, 0, 0, 0, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
    h.extend_from_slice(&0x5000u32.to_le_bytes()); // size of image
    h.extend_from_slice(&0x400u32.to_le_bytes()); // size of headers
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(&3u16.to_le_bytes()); // console
    h.extend_from_slice(&0x8160u16.to_le_bytes());
    for v in [0x100000u64, 0x1000, 0x100000, 0x1000] {
        h.extend_from_slice(&v.to_le_bytes());
    }
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(&16u32.to_le_bytes());
    let mut dirs = [(0u32, 0u32); 16];
    dirs[0] = (EDATA, edata.len() as u32);
    dirs[5] = (RELOC, reloc.len() as u32);
    for (rva, size) in dirs {
        h.extend_from_slice(&rva.to_le_bytes());
        h.extend_from_slice(&size.to_le_bytes());
    }
    let mut file_off = 0x400u32;
    let mut bodies = Vec::new();
    for (name, rva, body, flags) in sections {
        let raw = (body.len() as u32).next_multiple_of(0x200);
        h.extend_from_slice(name);
        h.extend_from_slice(&(body.len() as u32).to_le_bytes());
        h.extend_from_slice(&rva.to_le_bytes());
        h.extend_from_slice(&raw.to_le_bytes());
        h.extend_from_slice(&file_off.to_le_bytes());
        h.extend_from_slice(&[0; 12]);
        h.extend_from_slice(&flags.to_le_bytes());
        let mut padded = body.to_vec();
        padded.resize(raw as usize, 0);
        bodies.push(padded);
        file_off += raw;
    }
    out[0x80..0x80 + h.len()].copy_from_slice(&h);
    for b in bodies {
        out.extend_from_slice(&b);
    }
    out
}

fn model() -> (Image, fd_discover::Program, ClassIndex) {
    let image = Image::parse(build_image()).expect("the hand-built image loads");
    let program = fd_discover::discover(&image, &fd_discover::Options::default()).expect("discover");
    let index = {
        let view = View::of(&image, program.functions().map(|f| f.entry().0));
        let vtables = Vtables::find(&view);
        let input = Input {
            view: &view,
            vtables: &vtables,
            program: &program,
            image: &image,
            options: BuildOptions::default(),
        };
        ClassIndex::build(&input)
    };
    (image, program, index)
}

#[test]
fn msvc_rtti_hierarchy_and_slots() {
    let (_image, _program, index) = model();
    let names: Vec<&str> = index.classes().iter().map(|c| &*c.name).collect();
    assert_eq!(index.stats().with_rtti, 4, "{names:?}");
    let class = |n: &str| *index.find(n).first().unwrap_or_else(|| panic!("{n} in {names:?}"));
    let (base, derived, multi, i2) = (class("Base"), class("Derived"), class("Multi"), class("I2"));
    assert_eq!(index.class(derived).hierarchy, Hierarchy::Rtti);
    let bases = |c| index.bases(c).iter().map(|b| (b.class, b.offset)).collect::<Vec<_>>();
    assert_eq!(bases(derived), vec![(base, Some(0))]);
    assert_eq!(bases(multi), vec![(base, Some(0)), (i2, Some(8))]);
    assert!(index.tables(i2).is_empty(), "I2 has no vftable of its own");
    // Derived: [scalar deleting destructor, override, inherited].
    let slots = index.slots(index.primary(derived).unwrap());
    let kinds: Vec<MethodKind> = slots.iter().map(|s| s.kind).collect();
    assert_eq!(kinds, vec![MethodKind::DeletingDestructor, MethodKind::Override, MethodKind::Inherited]);
    assert_eq!(slots[2].owner, Some(base));
    // Multi's table for I2 at +8: an adjustor thunk to Multi's override.
    let secondary = index.table(multi, 8).expect("the I2-in-Multi vftable");
    let thunk = index.slots(secondary)[0];
    assert_eq!((thunk.kind, thunk.adjust), (MethodKind::Thunk, -8));
    assert_eq!(
        index.derived_name(slots[1].function),
        Some(DerivedName::Virtual { class: derived, offset: 0, slot: 1 })
    );
    // Constructors return this; destructors free it, the sized delete gives the size.
    let ctor = index
        .structors(derived)
        .iter()
        .find(|s| s.kind == StructorKind::Constructor)
        .expect("Derived's constructor");
    assert!(ctor.evidence.contains(fd_classes::StructorEvidence::RETURNS_THIS));
    assert_eq!(index.class(base).size, Some(16));
    assert_eq!(index.class(derived).size, Some(24));
}

#[test]
fn msvc_without_rtti_the_inference_finds_the_bases() {
    let image = Image::parse(build_image()).expect("load");
    let program = fd_discover::discover(&image, &fd_discover::Options::default()).expect("discover");
    let view = View::of(&image, program.functions().map(|f| f.entry().0));
    let vtables = Vtables::find(&view);
    let build = |use_rtti| {
        let input = Input {
            view: &view,
            vtables: &vtables,
            program: &program,
            image: &image,
            options: BuildOptions { use_rtti },
        };
        ClassIndex::build(&input)
    };
    let (truth, inferred) = (build(true), build(false));
    let e = fd_classes::Evaluation::compare(&truth, &inferred);
    // Derived -> Base and Multi -> Base by the calls of Base's constructor.
    assert_eq!((e.correct, e.wrong), (2, 0), "{e:?}");
}

#[test]
fn mutated_msvc_rtti_does_not_break_the_model() {
    mutate(&build_image(), ".rdata", 0xc0ffee);
}

/// The `/GR-` image with its vftables and its code mutated: the code evidence and the model
/// built from it neither panic nor take long.
#[test]
fn mutated_msvc_without_rtti_does_not_break_the_model() {
    let bytes = build_image_with(false);
    mutate(&bytes, ".rdata", 0xbeef);
    mutate(&bytes, ".text", 0xfeed);
}

/// Mutates 32-bit fields of `section` (RVAs, counts, offsets, signatures, code) and builds the
/// model of each mutant, with the code evidence.
fn mutate(bytes: &[u8], section: &str, seed: u64) {
    let rounds =
        std::env::var("FD_CLASSES_MUTATION_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(300u64);
    let image = Image::parse(bytes.to_vec()).expect("load");
    let (off, size) = image
        .sections()
        .find(|s| s.name == section)
        .map(|s| (s.file_off as usize, s.file_size as usize))
        .expect("the section");
    let mut rng = fd_testkit::Rng::new(seed);
    for round in 0..rounds {
        let mut copy = bytes.to_vec();
        for _ in 0..1 + rng.below(3) {
            let at = off + 4 * rng.below((size / 4) as u64) as usize;
            let value: u32 = match rng.below(5) {
                0 => 0,
                1 => u32::MAX,
                2 => rng.next_u32(),
                3 => RDATA + 4 * rng.below((size / 4) as u64) as u32,
                _ => 4_000_000,
            };
            copy[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let clock = std::time::Instant::now();
        let Ok(image) = Image::parse(copy) else { continue };
        let Ok(program) = fd_discover::discover(&image, &fd_discover::Options::default()) else { continue };
        let view = View::of(&image, program.functions().map(|f| f.entry().0));
        let mut vtables = Vtables::find(&view);
        fd_classes::add_code_evidence(&view, &program, &image, &mut vtables);
        let input = Input {
            view: &view,
            vtables: &vtables,
            program: &program,
            image: &image,
            options: BuildOptions::default(),
        };
        let index = ClassIndex::build(&input);
        for c in index.ids() {
            let _ = (index.bases(c), index.subtree(c), index.base_offset(c, ClassId(0)));
        }
        assert!(clock.elapsed().as_secs() < 5, "round {round}");
    }
}

/// The same classes built `/GR-`: no RTTI, vftables back to back. Every vftable is found from
/// the code that installs it (the runs split where the code refers to the next one), the
/// adjustor thunk makes the I2-in-Multi table Multi's secondary, and the hierarchy is inferred.
#[test]
fn msvc_without_rtti_tables_come_from_the_code() {
    let image = Image::parse(build_image_with(false)).expect("load");
    let program = fd_discover::discover(&image, &fd_discover::Options::default()).expect("discover");
    let view = View::of(&image, program.functions().map(|f| f.entry().0));
    let mut vtables = Vtables::find(&view);
    assert!(vtables.tables.iter().all(|t| t.evidence.is_empty()), "no metadata");
    let stats = fd_classes::add_code_evidence(&view, &program, &image, &mut vtables);
    assert_eq!((stats.installed, stats.secondary), (4, 1), "{stats:?}");
    let found: Vec<(u64, u32)> =
        vtables.tables.iter().filter(|t| !t.evidence.is_empty()).map(|t| (t.va - BASE, t.len)).collect();
    let rdata = u64::from(RDATA);
    assert_eq!(found, [(rdata, 3), (rdata + 24, 3), (rdata + 48, 3), (rdata + 72, 1)]);
    let input = Input {
        view: &view,
        vtables: &vtables,
        program: &program,
        image: &image,
        options: BuildOptions::default(),
    };
    let index = ClassIndex::build(&input);
    assert_eq!(index.classes().len(), 3, "{:?}", index.classes());
    let at = |rva: u64| index.table_at(BASE + rva).map(|(c, t)| (c, t.offset)).expect("a class table");
    let (base, derived, multi) = (at(rdata).0, at(rdata + 24).0, at(rdata + 48).0);
    assert_eq!(at(rdata + 72), (multi, 8));
    assert_eq!(&*index.class(base).name, &format!("class_{:x}", BASE + rdata));
    let bases = |c| index.bases(c).iter().map(|b| (b.class, b.offset, b.status)).collect::<Vec<_>>();
    assert_eq!(bases(derived), [(base, Some(0), fd_classes::Status::Likely)]);
    assert_eq!(bases(multi), [(base, Some(0), fd_classes::Status::Likely)]);
    let slots = index.slots(index.primary(derived).expect("primary"));
    let kinds: Vec<MethodKind> = slots.iter().map(|s| s.kind).collect();
    assert_eq!(kinds, [MethodKind::DeletingDestructor, MethodKind::Override, MethodKind::Inherited]);
    assert_eq!(index.slots(index.table(multi, 8).expect("secondary"))[0].kind, MethodKind::Thunk);
    assert_eq!(index.class(derived).size, Some(24));
}

/// An array of function pointers right behind a vftable with its locator, whose address the
/// code takes: it is no part of the table (GZDoom's `FMaterial`, 2 slots, had 122: the array
/// behind it read as its slots, its functions as `FMaterial::vfN`).
#[test]
fn an_array_behind_an_msvc_vftable_is_not_its_slots() {
    let image = Image::parse(build_image_full(true, true)).expect("load");
    let program = fd_discover::discover(&image, &fd_discover::Options::default()).expect("discover");
    let view = View::of(&image, program.functions().map(|f| f.entry().0));
    let mut vtables = Vtables::find(&view);
    fd_classes::add_code_evidence(&view, &program, &image, &mut vtables);
    let input = Input {
        view: &view,
        vtables: &vtables,
        program: &program,
        image: &image,
        options: BuildOptions::default(),
    };
    let index = ClassIndex::build(&input);
    let multi = *index.find("Multi").first().expect("Multi");
    let secondary = index.table(multi, 8).expect("the I2-in-Multi vftable");
    assert_eq!(index.slots(secondary).len(), 1);
}
