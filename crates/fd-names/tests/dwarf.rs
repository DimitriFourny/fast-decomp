//! The DWARF reader on fixtures built with the host compiler: C functions (static ones the
//! symbol table would not keep once stripped), parameters, `...`, floats, globals and statics;
//! C++ linkage names; mutants of the debug sections; and, with `FD_CORPUS`, node's DWARF.

use std::time::{Duration, Instant};

use fd_names::debug::{DebugInfo, ParamClass};
use fd_names::dwarf;

const C: &str = r#"
#include <stdarg.h>
int counter = 3;
static double scale = 2.5;
static int helper(int x, const char *name) { return x + name[0] + counter; }
double mix(float a, double b, long c) { return a * b + c * scale; }
int sum(int n, ...) {
    va_list ap; va_start(ap, n); int s = 0;
    for (int i = 0; i < n; i++) s += va_arg(ap, int);
    va_end(ap); return s;
}
int main(int argc, char **argv) {
    static int calls;
    calls++;
    scale += argc;
    return helper(argc, argv[0]) + sum(2, 3, 4) + (int)mix(1.0f, 2.0, argc) + calls;
}
"#;

const CPP: &str = r#"
struct Rect { int w, h; int area() const; static Rect square(int s); };
int Rect::area() const { return w * h; }
Rect Rect::square(int s) { Rect r; r.w = s; r.h = s; return r; }
namespace geo { int perimeter(const Rect &r) { return 2 * (r.w + r.h); } }
int main() { Rect r = Rect::square(3); return r.area() + geo::perimeter(r); }
"#;

fn build(source: &str, flags: &[&str]) -> Option<Vec<u8>> {
    if !fd_testkit::cc::cc_available() {
        println!("no host C compiler: DWARF fixtures skipped");
        return None;
    }
    let path = fd_testkit::cc::compile_c(source, flags).unwrap_or_else(|e| panic!("{e}"));
    Some(std::fs::read(path).unwrap_or_else(|e| panic!("{e}")))
}

fn function<'a>(info: &'a DebugInfo, name: &str) -> &'a fd_names::debug::DebugFunction {
    info.functions
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("no {name} in {:?}", info.functions))
}

fn params(f: &fd_names::debug::DebugFunction) -> Vec<(&str, &str, ParamClass)> {
    f.params.iter().flatten().map(|p| (p.name.as_str(), p.ty.as_str(), p.class)).collect()
}

#[test]
fn c_functions_parameters_and_globals() {
    let Some(file) = build(C, &["-g", "-O1", "-fno-inline"]) else { return };
    assert!(dwarf::has_dwarf(&file));
    let info = dwarf::read(&file).expect("the fixture has DWARF");
    let image = fd_image::Image::parse(file.clone()).expect("the fixture loads");
    // Every function DWARF names is at its symbol's address.
    for f in &info.functions {
        let at = image.symbols().find(|s| s.name == f.name).map(|s| s.va);
        assert_eq!(at, Some(f.va), "{}", f.name);
    }
    assert_eq!(
        params(function(&info, "helper")),
        [("x", "int", ParamClass::Int), ("name", "char const*", ParamClass::Int)]
    );
    assert_eq!(
        params(function(&info, "mix")),
        [
            ("a", "float", ParamClass::Float),
            ("b", "double", ParamClass::Float),
            ("c", "long int", ParamClass::Int)
        ]
    );
    assert_eq!(function(&info, "mix").ret, "double");
    let sum = function(&info, "sum");
    assert!(sum.variadic);
    assert_eq!(params(sum), [("n", "int", ParamClass::Int)]);
    assert_eq!(
        params(function(&info, "main")),
        [("argc", "int", ParamClass::Int), ("argv", "char**", ParamClass::Int)]
    );
    // Globals and file statics have an address; a function's static is not listed.
    let data: Vec<&str> = info.data.iter().map(|d| d.name.as_str()).collect();
    assert!(data.contains(&"counter") && data.contains(&"scale"), "{data:?}");
    assert!(!data.contains(&"calls"), "{data:?}");
    let counter = info.data.iter().find(|d| d.name == "counter").map(|d| d.va);
    assert_eq!(counter, image.symbols().find(|s| s.name == "counter").map(|s| s.va));
}

#[test]
fn cpp_linkage_names() {
    let Some(file) = build(CPP, &["-x", "c++", "-g", "-O1", "-fno-inline", "-fno-exceptions", "-fno-rtti"])
    else {
        return;
    };
    let info = dwarf::read(&file).expect("the fixture has DWARF");
    let area = function(&info, "_ZNK4Rect4areaEv");
    // The implicit object parameter comes first.
    assert_eq!(params(area), [("this", "struct Rect const* const", ParamClass::Int)]);
    function(&info, "_ZN4Rect6squareEi");
    let perimeter = function(&info, "_ZN3geo9perimeterERK4Rect");
    assert_eq!(params(perimeter), [("r", "struct Rect const&", ParamClass::Int)]);
}

#[test]
fn no_dwarf() {
    let Some(file) = build(C, &["-O1"]) else { return };
    assert!(!dwarf::has_dwarf(&file));
    assert!(dwarf::read(&file).is_err());
    assert!(dwarf::read(b"not an elf").is_err());
}

/// xorshift64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn mutated_debug_sections_are_bounded() {
    let Some(file) = build(C, &["-g", "-O1"]) else { return };
    let ranges = dwarf::debug_section_ranges(&file);
    assert!(!ranges.is_empty());
    let rounds: usize =
        std::env::var("FD_DWARF_MUTATIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(3_000);
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let (mut worst, mut read) = (Duration::ZERO, 0);
    for _ in 0..rounds {
        let mut b = file.clone();
        let range = &ranges[(rng.next() as usize) % ranges.len()];
        for _ in 0..1 + rng.next() % 6 {
            let i = range.start + (rng.next() as usize) % range.len();
            b[i] = match rng.next() % 3 {
                0 => rng.next() as u8,
                1 => 0xff,
                _ => b[i] ^ (1 << (rng.next() % 8)),
            };
        }
        let clock = Instant::now();
        let result = dwarf::read(&b);
        let time = clock.elapsed();
        assert!(time < Duration::from_millis(500), "a mutant took {time:?}");
        worst = worst.max(time);
        if let Ok(info) = result {
            read += 1;
            assert!(info.functions.len() < 1000);
        }
    }
    println!("{rounds} mutants: {read} read, worst {worst:?}");
}

#[test]
fn node_dwarf() {
    let Ok(corpus) = std::env::var("FD_CORPUS") else {
        println!("FD_CORPUS is not set: node's DWARF skipped");
        return;
    };
    let path = std::path::Path::new(&corpus).join("big/node");
    let Ok(file) = std::fs::read(&path) else {
        println!("{}: not readable, skipped", path.display());
        return;
    };
    let clock = Instant::now();
    let info = dwarf::read(&file).expect("node has DWARF");
    println!("node: {} functions, {} data in {:?}", info.functions.len(), info.data.len(), clock.elapsed());
    assert!(info.functions.len() > 1000);
}
