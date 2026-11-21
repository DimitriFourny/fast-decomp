//! Prints a generated function before and after `optimize`-style passes (a debugging aid).
use fd_ir::{Function, print, test_isa};
use fd_opt::r#gen::{GenConfig, Generator};

fn main() {
    let mut args = std::env::args().skip(1);
    let seed: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let blocks: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(4);
    let insts: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(3);
    let mut generator = Generator::new(&test_isa::ISA, &test_isa::ABI);
    let mut func = Function::new(&test_isa::ISA);
    generator.generate(&mut func, seed, &GenConfig::stress(blocks, insts));
    let mut text = String::new();
    print(&func, &mut text);
    println!("{text}");
    fd_opt::build_ssa(&mut func, &mut fd_opt::SsaScratch::new());
    let mut out = Function::new(&test_isa::ISA);
    func.compact_into(&mut out);
    text.clear();
    print(&out, &mut text);
    println!("{text}");
}
