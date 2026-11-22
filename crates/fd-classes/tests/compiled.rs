//! The class model of a C++ fixture compiled with the host `c++` (`tests/fixture.cpp` and
//! `tests/second_tu.cpp`), with and without RTTI and symbols: what the model must say, written
//! out here.

use std::path::{Path, PathBuf};

use fd_classes::{
    BuildOptions, ClassId, ClassIndex, DerivedName, Hierarchy, Input, MethodKind, Status, StructorKind,
};
use fd_data::{View, Vtables};
use fd_discover::Program;
use fd_image::Image;

const FIXTURE: &str = include_str!("fixture.cpp");
const SECOND: &str = include_str!("second_tu.cpp");

/// The second translation unit, written where the compiler can read it (its name carries a hash
/// of its text, so the fixture cache sees a change).
fn second_tu() -> PathBuf {
    let hash = SECOND
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let dir = fd_testkit::cc::scratch_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("classes-second-{hash:016x}.cpp"));
    if !path.is_file() {
        let tmp = dir.join(format!(
            "classes-second-{hash:016x}.{}.{:?}.tmp",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&tmp, SECOND).expect("write the second translation unit");
        std::fs::rename(&tmp, &path).expect("rename");
    }
    path
}

fn compile(flags: &[&str]) -> Option<PathBuf> {
    if !fd_testkit::cc::cxx_available() {
        eprintln!("skipped: no host c++");
        return None;
    }
    let second = second_tu();
    let mut all: Vec<&str> = flags.to_vec();
    let second = second.to_string_lossy().into_owned();
    all.push(&second);
    Some(fd_testkit::cc::compile_cxx(FIXTURE, &all).unwrap_or_else(|e| panic!("{e}")))
}

struct Built {
    image: Image,
    program: Program,
    index: ClassIndex,
}

fn build_with(path: &Path, threads: usize, use_rtti: bool) -> Built {
    build_from(path, threads, use_rtti, true)
}

/// The model as the pipeline builds it (the vtables' code evidence added); without `metadata`
/// from the code evidence alone.
fn build_from(path: &Path, threads: usize, use_rtti: bool, metadata: bool) -> Built {
    let image = Image::open(path).expect("load");
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("pool");
    let program =
        pool.install(|| fd_discover::discover(&image, &fd_discover::Options::default())).expect("discover");
    let index = {
        let view = View::of(&image, program.functions().map(|f| f.entry().0));
        let mut vtables = Vtables::find_with(&view, fd_data::FindOptions { metadata });
        pool.install(|| fd_classes::add_code_evidence(&view, &program, &image, &mut vtables));
        let input = Input {
            view: &view,
            vtables: &vtables,
            program: &program,
            image: &image,
            options: BuildOptions { use_rtti },
        };
        pool.install(|| ClassIndex::build(&input))
    };
    Built { image, program, index }
}

fn class(index: &ClassIndex, name: &str) -> ClassId {
    match index.find(name).as_slice() {
        [one] => *one,
        other => {
            panic!("{name}: {other:?} in {:?}", index.classes().iter().map(|c| &c.name).collect::<Vec<_>>())
        }
    }
}

/// The entry of the function with symbol `name`.
fn symbol(built: &Built, name: &str) -> u64 {
    built.image.symbols().find(|s| s.name == name).unwrap_or_else(|| panic!("no symbol {name}")).va
}

fn kinds(index: &ClassIndex, c: ClassId) -> Vec<MethodKind> {
    index.slots(index.primary(c).expect("a primary table")).iter().map(|s| s.kind).collect()
}

fn owners(index: &ClassIndex, c: ClassId) -> Vec<String> {
    index
        .slots(index.primary(c).expect("a primary table"))
        .iter()
        .map(|s| s.owner.map_or("-".to_string(), |o| index.class(o).name.to_string()))
        .collect()
}

fn bases(index: &ClassIndex, c: ClassId) -> Vec<(String, Option<i64>, bool)> {
    index.bases(c).iter().map(|b| (index.class(b.class).name.to_string(), b.offset, b.is_virtual)).collect()
}

#[test]
fn rtti_and_symbols() {
    let Some(path) = compile(&["-O2"]) else { return };
    let built = build_with(&path, 4, true);
    let index = &built.index;
    use MethodKind::*;
    let mid = class(index, "Mid");
    let leaf = class(index, "Leaf");
    assert_eq!(index.class(mid).hierarchy, Hierarchy::Rtti);
    assert_eq!(bases(index, mid), vec![("Base".into(), Some(0), false)]);
    assert_eq!(
        kinds(index, class(index, "Base")),
        vec![Destructor, DeletingDestructor, Introduced, Introduced]
    );
    assert_eq!(kinds(index, mid), vec![Destructor, DeletingDestructor, Override, Inherited, Introduced]);
    assert_eq!(owners(index, mid), ["Mid", "Mid", "Mid", "Base", "Mid"]);
    assert_eq!(
        kinds(index, leaf),
        vec![Destructor, DeletingDestructor, Inherited, Inherited, Override, Introduced]
    );
    assert_eq!(owners(index, leaf), ["Leaf", "Leaf", "Mid", "Base", "Leaf", "Leaf"]);
    assert_eq!(index.derived(mid), &[leaf]);
    // The destructor slots' statuses come from the symbols.
    assert!(index.slots(index.primary(mid).unwrap()).iter().take(2).all(|s| s.status == Status::Rtti));

    // Multiple inheritance: a secondary table at +16 (after I1's vptr and int) whose overridden
    // slots are thunks.
    let multi = class(index, "Multi");
    assert_eq!(bases(index, multi), vec![("I1".into(), Some(0), false), ("I2".into(), Some(16), false)]);
    let offsets: Vec<i64> = index.tables(multi).iter().map(|t| t.offset).collect();
    assert_eq!(offsets, vec![0, 16]);
    let secondary = index.table(multi, 16).unwrap();
    let a2 = symbol(&built, "_ZN5Multi2a2Ev");
    let thunk = index.slots(secondary)[2];
    assert_eq!((thunk.kind, thunk.target, thunk.adjust), (Thunk, a2, -16), "{:?}", index.slots(secondary));

    // Virtual inheritance: the bases, their virtual base, and no construction vtable as a class.
    let diamond = class(index, "Diamond");
    assert_eq!(bases(index, diamond), vec![("VL".into(), Some(0), false), ("VR".into(), Some(8), false)]);
    let vl = class(index, "VL");
    let vb = bases(index, vl);
    assert_eq!((vb.len(), vb[0].0.as_str(), vb[0].2), (1, "VB", true));
    assert_eq!(index.stats().construction_tables, 4, "the tables of VL-in-Diamond and VR-in-Diamond");
    assert!(index.tables(class(index, "VR")).is_empty(), "VR's only tables are construction tables");
    let diamond_offsets: Vec<i64> = index.tables(diamond).iter().map(|t| t.offset).collect();
    assert_eq!(diamond_offsets, vec![0, 8, 16]);

    // Templates, and an abstract base that only RTTI knows.
    for name in ["Box<int>", "Box<double>"] {
        assert_eq!(kinds(index, class(index, name)), vec![Destructor, DeletingDestructor, Introduced]);
    }
    let imp = class(index, "Impl");
    assert_eq!(bases(index, imp), vec![("Abstract".into(), Some(0), false)]);
    assert!(index.tables(class(index, "Abstract")).is_empty());

    // Two classes of one name, in two anonymous namespaces: two classes, two identifiers.
    let same = index.find("(anonymous namespace)::Same");
    assert_eq!(same.len(), 2, "{same:?}");
    assert_ne!(index.class(same[0]).ident, index.class(same[1]).ident);
    assert_ne!(index.class(same[0]).type_info, index.class(same[1]).type_info);

    // Constructor and destructor candidates.
    let ctor = symbol(&built, "_ZN3MidC2Ev");
    let s = index.structors(mid).iter().find(|s| s.function == ctor).expect("Mid's constructor");
    assert_eq!(s.kind, StructorKind::Constructor);
    let d0 = symbol(&built, "_ZN3MidD0Ev");
    assert!(index.roles(d0).count() >= 1);
    assert_eq!(index.class(mid).size, Some(16));
    // Virtual slots: the function, its table, its owner.
    let g = symbol(&built, "_ZN4Base1gEv");
    assert!(index.roles(g).count() >= 3, "Base::g sits in Base's, Mid's and Leaf's tables");
    let _ = built.program.num_functions();
}

#[test]
fn stripped_images_get_derived_names() {
    let (Some(full), Some(stripped)) = (compile(&["-O2"]), compile(&["-O2", "-s"])) else { return };
    let named = build_with(&full, 2, true);
    let built = build_with(&stripped, 2, true);
    let index = &built.index;
    // Same code (`-s` only drops the symbol table): addresses from the unstripped build.
    let mid = class(index, "Mid");
    let h = symbol(&named, "_ZN3Mid1hEv");
    assert_eq!(index.derived_name(h), Some(DerivedName::Virtual { class: mid, offset: 0, slot: 4 }));
    let d0 = symbol(&named, "_ZN3MidD0Ev");
    assert_eq!(
        index.derived_name(d0),
        Some(DerivedName::Structor { class: mid, kind: StructorKind::DeletingDestructor, number: 1 })
    );
    let g = symbol(&named, "_ZN4Base1gEv");
    assert_eq!(
        index.derived_name(g),
        Some(DerivedName::Virtual { class: class(index, "Base"), offset: 0, slot: 3 })
    );
    // Destructor slots without symbols: from the code (likely).
    let base = class(index, "Base");
    assert_eq!(&kinds(index, base)[..2], &[MethodKind::Destructor, MethodKind::DeletingDestructor]);
    assert_eq!(index.slots(index.primary(base).unwrap())[0].status, Status::Likely);
}

#[test]
fn without_rtti_the_hierarchy_is_inferred() {
    let (Some(rtti), Some(plain)) = (compile(&["-O2"]), compile(&["-O2", "-fno-rtti"])) else { return };
    let truth = build_with(&rtti, 2, true);
    let built = build_with(&plain, 2, true);
    let index = &built.index;
    // Names from the `_ZTV` symbols; no RTTI.
    let mid = class(index, "Mid");
    assert_eq!(index.class(mid).name_source, fd_classes::NameSource::Symbol);
    assert_eq!(index.stats().with_rtti, 0);
    // Every inferred edge names a true ancestor (by the RTTI build); Mid's base is found.
    let mut edges = 0;
    for c in index.ids() {
        for b in index.bases(c) {
            assert_eq!(b.status, Status::Likely);
            let (d, a) = (&index.class(c).name, &index.class(b.class).name);
            let (td, ta) = (class(&truth.index, d), class(&truth.index, a));
            assert!(truth.index.base_offset(td, ta).is_some(), "{d} -> {a} is no ancestry");
            edges += 1;
        }
    }
    assert!(edges >= 1);
    assert_eq!(bases(index, mid), vec![("Base".into(), Some(0), false)]);
    assert_eq!(index.class(mid).hierarchy, Hierarchy::Likely);
    // Stripped too: the same classes, named by address.
    let Some(bare) = compile(&["-O2", "-fno-rtti", "-s"]) else { return };
    let stripped = build_with(&bare, 2, true);
    assert_eq!(stripped.index.classes().len(), index.classes().len());
    assert!(stripped.index.classes().iter().all(|c| c.name.starts_with("class_")));
}

/// `-fno-rtti -s`, and the headers ignored too: the tables the code installs are the ones the
/// header layout gives, at the same addresses and of the same lengths; every inferred edge is
/// a true ancestry.
#[test]
fn tables_from_code_alone() {
    let (Some(rtti), Some(plain), Some(bare)) =
        (compile(&["-O2"]), compile(&["-O2", "-fno-rtti"]), compile(&["-O2", "-fno-rtti", "-s"]))
    else {
        return;
    };
    let truth = build_with(&rtti, 2, true);
    let named = build_with(&plain, 2, true);
    let layout = build_with(&bare, 2, true);
    let code = build_from(&bare, 2, true, false);
    let tables = |b: &Built| -> Vec<(u64, u32, i64)> {
        let mut v: Vec<_> = b.index.all_tables().iter().map(|t| (t.address, t.len, t.offset)).collect();
        v.sort_unstable();
        v
    };
    let (by_layout, by_code) = (tables(&layout), tables(&code));
    for t in &by_code {
        assert!(by_layout.contains(t), "{t:x?} not in {by_layout:x?}");
    }
    assert!(by_code.len() >= 8, "{by_code:x?}");
    // `-s` drops only the symbols: the classes are named by the `-fno-rtti` build's `_ZTV`
    // symbols at the same addresses, and known to the RTTI build by those names.
    let name = |c: ClassId| -> Option<String> {
        let at = code.index.primary(c)?.address;
        let (k, _) = named.index.table_at(at)?;
        Some(named.index.class(k).name.to_string())
    };
    let mut edges = 0;
    for c in code.index.ids() {
        for b in code.index.bases(c) {
            let (Some(d), Some(a)) = (name(c), name(b.class)) else { continue };
            let (td, ta) = (class(&truth.index, &d), class(&truth.index, &a));
            assert!(truth.index.base_offset(td, ta).is_some(), "{d} -> {a} is no ancestry");
            edges += 1;
        }
    }
    assert!(edges >= 1);
}

#[test]
fn the_same_model_for_any_thread_count() {
    for flags in [&["-O2"][..], &["-O2", "-fno-rtti", "-s"]] {
        let Some(path) = compile(flags) else { return };
        let one = format!("{:?}", build_with(&path, 1, true).index);
        let four = format!("{:?}", build_with(&path, 4, true).index);
        assert_eq!(one, four, "{flags:?}");
    }
}

#[test]
fn the_inference_alone_against_rtti() {
    let Some(path) = compile(&["-O2"]) else { return };
    let truth = build_with(&path, 2, true);
    let inferred = build_with(&path, 2, false);
    let e = fd_classes::Evaluation::compare(&truth.index, &inferred.index);
    assert_eq!(e.wrong, 0, "{e:?}");
    assert!(e.correct >= 1, "{e:?}");
}

/// Mutants of an image's data (`sections`, named): a word of one of them replaced; each mutant
/// loads (or is refused), discovers and builds its model within a time bound, without a panic.
pub fn mutate_and_build(bytes: &[u8], sections: &[&str], rounds: u64) {
    let image = Image::parse(bytes.to_vec()).expect("the original loads");
    let ranges: Vec<(usize, usize)> = image
        .sections()
        .filter(|s| sections.contains(&s.name))
        .map(|s| (s.file_off as usize, s.file_size as usize))
        .filter(|&(_, size)| size >= 8)
        .collect();
    assert!(!ranges.is_empty());
    let mut rng = fd_testkit::Rng::new(0x5eed_c1a5);
    for round in 0..rounds {
        let mut copy = bytes.to_vec();
        for _ in 0..1 + rng.below(4) {
            let (off, size) = ranges[rng.below(ranges.len() as u64) as usize];
            let at = off + 8 * rng.below((size / 8) as u64) as usize;
            let value: u64 = match rng.below(6) {
                0 => 0,
                1 => u64::MAX,
                2 => rng.next_u64(),
                3 => (-(rng.below(64) as i64) * 8) as u64,
                4 => (2u64 << 32) | rng.below(4),
                _ => {
                    // Another word of the same data (a pointer to a neighbour, a count).
                    let (o2, s2) = ranges[rng.below(ranges.len() as u64) as usize];
                    let from = o2 + 8 * rng.below((s2 / 8) as u64) as usize;
                    u64::from_le_bytes(bytes[from..from + 8].try_into().unwrap_or_default())
                }
            };
            if let Some(slot) = copy.get_mut(at..at + 8) {
                slot.copy_from_slice(&value.to_le_bytes());
            }
        }
        let clock = std::time::Instant::now();
        let Ok(image) = Image::parse(copy) else { continue };
        let Ok(program) = fd_discover::discover(&image, &fd_discover::Options::default()) else { continue };
        let view = View::of(&image, program.functions().map(|f| f.entry().0));
        let vtables = Vtables::find(&view);
        for use_rtti in [true, false] {
            let input = Input {
                view: &view,
                vtables: &vtables,
                program: &program,
                image: &image,
                options: BuildOptions { use_rtti },
            };
            let index = ClassIndex::build(&input);
            // Every query answers.
            for c in index.ids() {
                let _ = (index.bases(c), index.derived(c), index.structors(c), index.subtree(c));
                for t in index.tables(c) {
                    let _ = index.implementations(c, t.offset, 0);
                }
            }
        }
        assert!(clock.elapsed().as_secs() < 10, "round {round}: {:?}", clock.elapsed());
    }
}

fn rounds() -> u64 {
    std::env::var("FD_CLASSES_MUTATION_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(150)
}

#[test]
fn mutated_rtti_and_vtables_do_not_break_the_model() {
    let Some(path) = compile(&["-O2"]) else { return };
    let bytes = std::fs::read(&path).expect("read");
    mutate_and_build(&bytes, &[".data.rel.ro", ".rodata", ".rela.dyn"], rounds());
}
