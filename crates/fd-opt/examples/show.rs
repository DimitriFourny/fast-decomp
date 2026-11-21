//! Prints a generated function before and after `optimize` (a debugging aid):
//! `cargo run -p fd-opt --example show -- SEED BLOCKS INSTS_PER_BLOCK`.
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
    let stats = fd_opt::optimize(&mut func, &mut fd_opt::OptScratch::new());
    text.clear();
    print(&func, &mut text);
    println!("{text}");
    println!("{stats:?}");
}
