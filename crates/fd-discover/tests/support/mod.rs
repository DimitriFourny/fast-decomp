//! Shared helpers of the integration tests.
#![allow(dead_code)]

use std::collections::BTreeSet;

use fd_core::{BlockEnd, FuncGraph, FuncGraphBuilder};
use fd_discover::{Options, Program, discover};
use fd_image::Image;
use fd_testkit::iced_x86::{Decoder, DecoderOptions};

/// The noreturn predicates the pipeline passes: `fd-libdata`'s catalogue for the image's ABI.
pub fn library(image: &Image) -> &'static fd_libdata::Library {
    fd_libdata::Library::for_abi(match image.abi() {
        fd_image::Abi::Win64 => fd_libdata::Abi::Win64,
        fd_image::Abi::SysV => fd_libdata::Abi::SysV,
        fd_image::Abi::Darwin => fd_libdata::Abi::DarwinArm64,
    })
}

/// Discovery with the library's noreturn knowledge; `tweak` adjusts the other options.
pub fn run_with(image: &Image, tweak: impl FnOnce(&mut Options<'_>)) -> Program {
    let lib = library(image);
    let noreturn_import = |name: &str, library: Option<&str>| lib.is_noreturn(name, library);
    let noreturn_symbol = |name: &str| lib.is_noreturn_symbol(name);
    let mut options = Options {
        noreturn_import: &noreturn_import,
        noreturn_symbol: Some(&noreturn_symbol),
        ..Options::default()
    };
    tweak(&mut options);
    discover(image, &options).expect("x86-64 image")
}

pub fn run(image: &Image) -> Program {
    run_with(image, |_| {})
}

/// A minimal static ELF64 x86-64 executable: `text` mapped read+execute at `TEXT`, `rodata`
/// read-only at `RODATA`, `data` read+write at `DATA`. No sections, symbols or relocations; the
/// entry point is `entry`.
pub const TEXT: u64 = 0x40_1000;
pub const RODATA: u64 = 0x50_0000;
pub const DATA: u64 = 0x60_0000;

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
