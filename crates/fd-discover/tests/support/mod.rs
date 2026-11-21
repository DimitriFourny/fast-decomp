//! Shared helpers of the integration tests.
#![allow(dead_code)]

use std::collections::BTreeSet;

use fd_core::{BlockEnd, FuncGraph, FuncGraphBuilder, Va};
use fd_discover::{Options, Program, discover};
use fd_image::Image;
use iced_x86::code_asm::{CodeAssembler, CodeLabel};
use iced_x86::{
    BlockEncoderOptions, Code, Decoder, DecoderOptions, IcedError, Instruction, MemoryOperand, Register,
};

/// The noreturn predicates the pipeline passes: `fd-libdata`'s catalogue for the image's ABI.
pub fn library(image: &Image) -> &'static fd_libdata::Library {
    fd_libdata::Library::for_abi(match image.abi() {
        fd_image::Abi::Win64 => fd_libdata::Abi::Win64,
        fd_image::Abi::SysV => fd_libdata::Abi::SysV,
        fd_image::Abi::Darwin => fd_libdata::Abi::DarwinArm64,
    })
}

/// What a test changes about the default options.
#[derive(Clone, Copy)]
pub struct Setup<'e> {
    pub entries: &'e [u64],
    pub hints: bool,
    pub pointers: bool,
    pub gaps: bool,
    pub unproven_tables: bool,
}

impl Default for Setup<'_> {
    fn default() -> Self {
        Setup { entries: &[], hints: true, pointers: true, gaps: true, unproven_tables: true }
    }
}

/// Discovery with the library's noreturn knowledge, as the pipeline runs it.
pub fn run_setup(image: &Image, setup: Setup<'_>) -> Program {
    let lib = library(image);
    let noreturn_import = |name: &str, library: Option<&str>| lib.is_noreturn(name, library);
    let noreturn_symbol = |name: &str| lib.is_noreturn_symbol(name);
    let options = Options {
        noreturn_import: &noreturn_import,
        noreturn_symbol: Some(&noreturn_symbol),
        extra_entries: setup.entries,
        use_hints: setup.hints,
        unproven_tables: setup.unproven_tables,
        pointer_scan: setup.pointers,
        gap_scan: setup.gaps,
    };
    discover(image, &options).expect("x86-64 image")
}

pub fn run(image: &Image) -> Program {
    run_setup(image, Setup::default())
}

/// Discovery from the given entries only: no pointer candidates, no gap scan.
pub fn run_entries(image: &Image, entries: &[u64]) -> Program {
    run_setup(image, Setup { entries, pointers: false, gaps: false, ..Setup::default() })
}

/// Where [`mini_elf`] maps its three segments.
pub const TEXT: u64 = 0x40_1000;
pub const RODATA: u64 = 0x50_0000;
pub const DATA: u64 = 0x60_0000;

/// A minimal static ELF64 x86-64 executable: `text` mapped read+execute at `TEXT`, `rodata`
/// read-only at `RODATA`, `data` read+write at `DATA`. No sections, symbols or relocations; the
/// entry point is `entry`.
pub fn mini_elf(text: &[u8], rodata: &[u8], data: &[u8], entry: u64) -> Image {
    let segments: [(&[u8], u64, u32); 3] = [(text, TEXT, 5), (rodata, RODATA, 4), (data, DATA, 6)];
    let present: Vec<_> = segments.iter().filter(|s| !s.0.is_empty()).collect();
    let header_size = 64 + 56 * present.len();
    let mut file = vec![0u8; header_size.next_multiple_of(0x1000)];
    let mut phdrs = Vec::new();
    for (bytes, va, flags) in present {
        let offset = file.len() as u64;
        file.extend_from_slice(bytes);
        file.resize(file.len().next_multiple_of(0x1000), 0);
        let mut ph = Vec::new();
        ph.extend_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        ph.extend_from_slice(&flags.to_le_bytes());
        for value in [offset, *va, *va, bytes.len() as u64, bytes.len() as u64, 0x1000] {
            ph.extend_from_slice(&value.to_le_bytes());
        }
        phdrs.push(ph);
    }
    let mut eh = Vec::new();
    eh.extend_from_slice(b"\x7FELF\x02\x01\x01\x00\0\0\0\0\0\0\0\0");
    eh.extend_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    eh.extend_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    eh.extend_from_slice(&1u32.to_le_bytes());
    eh.extend_from_slice(&entry.to_le_bytes());
    eh.extend_from_slice(&64u64.to_le_bytes()); // e_phoff
    eh.extend_from_slice(&0u64.to_le_bytes()); // e_shoff
    eh.extend_from_slice(&0u32.to_le_bytes());
    for value in [64u16, 56, phdrs.len() as u16, 64, 0, 0] {
        eh.extend_from_slice(&value.to_le_bytes());
    }
    file[..64].copy_from_slice(&eh);
    for (i, ph) in phdrs.iter().enumerate() {
        file[64 + 56 * i..64 + 56 * (i + 1)].copy_from_slice(ph);
    }
    Image::parse(file).expect("mini ELF loads")
}

/// Assembles code at [`TEXT`]. `build` emits the instructions and returns the labels whose
/// addresses the test needs; they come back in the same order.
pub fn asm(
    build: impl FnOnce(&mut CodeAssembler) -> Result<Vec<CodeLabel>, IcedError>,
) -> (Vec<u8>, Vec<u64>) {
    let mut a = CodeAssembler::new(64).expect("assembler");
    let labels = build(&mut a).expect("instructions encode");
    let result =
        a.assemble_options(TEXT, BlockEncoderOptions::RETURN_NEW_INSTRUCTION_OFFSETS).expect("assembles");
    let addresses = labels.iter().map(|label| result.label_ip(label).expect("label is set")).collect();
    (result.inner.code_buffer, addresses)
}

/// `lea reg, [rip + target]` for an absolute `target` (the assembler only takes labels there).
pub fn lea_rip(a: &mut CodeAssembler, reg: Register, target: u64) -> Result<(), IcedError> {
    let memory = MemoryOperand::with_base_displ(Register::RIP, target as i64);
    a.add_instruction(Instruction::with2(Code::Lea_r64_m, reg, memory)?)
}

/// The graph of the function that starts at `entry`.
pub fn graph_at(program: &Program, entry: u64) -> FuncGraph {
    let id = program.function_at(Va(entry)).unwrap_or_else(|| panic!("no function at {entry:#x}"));
    let mut graph = FuncGraph::new();
    program.function(id).graph(&mut FuncGraphBuilder::new(), &mut graph).expect("valid graph");
    graph
}

/// `(start, end kind)` of every block of a graph.
pub fn ends(graph: &FuncGraph) -> Vec<(u64, BlockEnd)> {
    graph.blocks().iter().map(|b| (b.start.0, b.end_kind)).collect()
}

/// Builds the `FuncGraph` of every function and checks, against the image bytes, what a graph
/// claims: every block decodes instruction by instruction exactly to its end, an `Invalid` block
/// is followed by bytes that do not decode, and blocks of one function do not overlap (the
/// builder validates that). Returns every instruction start.
pub fn check_graphs(image: &Image, program: &Program) -> BTreeSet<u64> {
    let mut starts = BTreeSet::new();
    let mut builder = FuncGraphBuilder::new();
    let mut graph = FuncGraph::new();
    for function in program.functions() {
        if let Err(error) = function.graph(&mut builder, &mut graph) {
            panic!("function {:#x}: {error}", function.entry().0);
        }
        assert_eq!(graph.entry(), function.entry());
        if graph.num_blocks() == 0 {
            continue;
        }
        assert!(graph.entry_block().is_some(), "{:#x}: no entry block", function.entry().0);
        for block in graph.blocks().iter() {
            let len = (block.end.0 - block.start.0) as usize;
            let bytes =
                image.bytes_from(block.start.0).unwrap_or_else(|| panic!("{:#x} unmapped", block.start.0));
            assert!(bytes.len() >= len, "block {:#x} runs past its mapping", block.start.0);
            let mut decoder = Decoder::with_ip(64, &bytes[..len], block.start.0, DecoderOptions::NONE);
            while decoder.can_decode() {
                let at = decoder.ip();
                let instruction = decoder.decode();
                assert!(!instruction.is_invalid(), "{at:#x}: invalid instruction inside a block");
                starts.insert(at);
            }
            assert_eq!(decoder.ip(), block.end.0, "block {:#x} does not end on a boundary", block.start.0);
            if block.end_kind == BlockEnd::Invalid {
                let rest = &bytes[len..];
                let next = Decoder::with_ip(64, rest, block.end.0, DecoderOptions::NONE).decode();
                assert!(next.is_invalid(), "{:#x}: Invalid block followed by valid code", block.end.0);
            }
        }
    }
    starts
}
