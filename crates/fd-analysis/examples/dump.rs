//! temp
use fd_core::{FuncGraph, FuncGraphBuilder, Va};
use fd_discover::{Options, discover};
use fd_image::Image;
use fd_ir::Function;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let image = Image::open(&args[0]).unwrap();
    let lib = fd_libdata::Library::for_abi(match image.abi() {
        fd_image::Abi::Win64 => fd_libdata::Abi::Win64,
        fd_image::Abi::SysV => fd_libdata::Abi::SysV,
        fd_image::Abi::Darwin => fd_libdata::Abi::DarwinArm64,
    });
    let noreturn_import = |name: &str, library: Option<&str>| lib.is_noreturn(name, library);
    let noreturn_symbol = |name: &str| lib.is_noreturn_symbol(name);
    let options = Options {
        noreturn_import: &noreturn_import,
        noreturn_symbol: Some(&noreturn_symbol),
        ..Options::default()
    };
    let program = discover(&image, &options).unwrap();
    let abi = if image.abi() == fd_image::Abi::Win64 { &fd_x86::WIN64 } else { &fd_x86::SYSV };
    let code = |va: Va, len: usize| image.bytes_from(va.0).and_then(|bytes| bytes.get(..len));
    let mut builder = FuncGraphBuilder::new();
    let mut graph = FuncGraph::new();
    let mut ir = Function::new(&fd_x86::ISA);
    let mut scratch = fd_x86::LiftScratch::new();
    let mut opt = fd_opt::OptScratch::new();
    for function in program.functions() {
        let name = function.name().unwrap_or("");
        let hex = format!("{:#x}", function.entry().0);
        if !args[1..].iter().any(|a| a == name || *a == hex) {
            continue;
        }
        function.graph(&mut builder, &mut graph).unwrap();
        fd_x86::lift(&graph, &code, abi, &mut ir, &mut scratch);
        fd_opt::optimize(&mut ir, &mut opt);
        let mut text = String::new();
        fd_ir::print(&ir, &mut text);
        println!("; {name} {hex}\n{text}");
    }
}
