//! Which compiler family made an image, from what the file still says (IMAGE.md, "Compiler
//! family"). The family decides nothing about the calling convention (the ABI does); it tells
//! later stages what the compiler may have done to a function's interface: gcc and clang
//! remove the result of a local function nobody reads, Microsoft's compiler without
//! link-time code generation does not.

use crate::image::Image;
use crate::types::{Compiler, Format, SectionKind, Toolchain};

/// The marks the mingw-w64 runtime and gcc leave in a PE's data: the runtime's pseudo-relocation
/// messages (linked into every mingw-w64 program) and gcc's identification comments.
const GNU_STRINGS: [&[u8]; 2] = [b"Mingw-w64 runtime failure", b"GCC: ("];
/// How much read-only data is searched for those marks (the largest corpus input has 30 MB).
const SCAN_LIMIT: usize = 256 << 20;

pub(crate) fn identify(image: &Image) -> Toolchain {
    match image.format() {
        Format::Elf => return Toolchain { compiler: Compiler::Gnu, evidence: "an ELF file (gcc or clang)" },
        Format::MachO => return Toolchain { compiler: Compiler::Gnu, evidence: "a Mach-O file (clang)" },
        Format::Pe => {}
    }
    let data = image.data();
    if has_rich_header(data) {
        return Toolchain { compiler: Compiler::Msvc, evidence: "the Rich header of Microsoft's linker" };
    }
    let library = |pred: &dyn Fn(&str) -> bool| image.libraries().any(|l| pred(&l.to_ascii_lowercase()));
    if library(&|l| {
        l.starts_with("libgcc_s_")
            || l.starts_with("libstdc++")
            || l.starts_with("libwinpthread")
            || l == "libc++.dll"
    }) {
        return Toolchain { compiler: Compiler::Gnu, evidence: "an import of the GNU runtime's libraries" };
    }
    if has_gnu_strings(image) {
        return Toolchain { compiler: Compiler::Gnu, evidence: "strings of the mingw-w64 runtime or of gcc" };
    }
    let linker = linker_major(data);
    if linker == Some(2) {
        return Toolchain { compiler: Compiler::Gnu, evidence: "the linker version of GNU ld" };
    }
    if library(&|l| {
        l.starts_with("vcruntime") || l.starts_with("msvcp") || (l.starts_with("msvcr") && l != "msvcrt.dll")
    }) {
        return Toolchain { compiler: Compiler::Msvc, evidence: "an import of Microsoft's C++ runtime" };
    }
    if linker.is_some_and(|major| major >= 6) {
        return Toolchain {
            compiler: Compiler::Msvc,
            evidence: "the linker version of Microsoft's linker (or lld-link), no mark of the GNU runtime",
        };
    }
    Toolchain { compiler: Compiler::Unknown, evidence: "nothing in the file says" }
}

fn rd32(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// `MajorLinkerVersion` of the optional header.
fn linker_major(data: &[u8]) -> Option<u8> {
    let pe = rd32(data, 0x3c)? as usize;
    data.get(pe.checked_add(26)?).copied()
}

/// The record Microsoft's linker writes between the DOS stub and the PE header: `DanS` ^ key,
/// (tool, count) pairs ^ key, then `Rich` and the key.
fn has_rich_header(data: &[u8]) -> bool {
    let Some(pe) = rd32(data, 0x3c) else { return false };
    let Some(stub) = data.get(..(pe as usize).min(data.len())) else { return false };
    let Some(rich) = stub.windows(4).rposition(|w| w == b"Rich") else { return false };
    let Some(key) = rd32(stub, rich + 4) else { return false };
    let dans = u32::from_le_bytes(*b"DanS");
    (0..rich).step_by(4).any(|at| rd32(stub, at).is_some_and(|w| w ^ key == dans))
}

fn has_gnu_strings(image: &Image) -> bool {
    let mut left = SCAN_LIMIT;
    for section in image.sections() {
        if !matches!(section.kind, SectionKind::ReadOnlyData | SectionKind::Data) {
            continue;
        }
        let Some(bytes) = image.bytes_from(section.va) else { continue };
        let len = bytes.len().min(usize::try_from(section.file_size).unwrap_or(usize::MAX)).min(left);
        left -= len;
        if GNU_STRINGS.iter().any(|needle| find(&bytes[..len], needle)) {
            return true;
        }
    }
    false
}

/// Substring search by the needle's first byte (the marks start with a capital letter, rare
/// in data).
fn find(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else { return true };
    let mut at = 0;
    while let Some(i) = hay.get(at..).and_then(|h| h.iter().position(|&b| b == first)) {
        let start = at + i + 1;
        if hay.get(start..start + rest.len()) == Some(rest) {
            return true;
        }
        at = start;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_header_needs_its_start_mark() {
        let key = 0x1234_5678u32;
        let mut file = vec![0u8; 0x40];
        file.extend_from_slice(&(u32::from_le_bytes(*b"DanS") ^ key).to_le_bytes());
        file.extend_from_slice(&[0; 12]);
        file.extend_from_slice(&((0x0104u32 << 16 | 33030) ^ key).to_le_bytes());
        file.extend_from_slice(&(3 ^ key).to_le_bytes());
        file.extend_from_slice(b"Rich");
        file.extend_from_slice(&key.to_le_bytes());
        let pe = file.len() as u32;
        file[0x3c..0x40].copy_from_slice(&pe.to_le_bytes());
        assert!(has_rich_header(&file));
        // The word `Rich` alone (a DOS stub's text) is no Rich header.
        let mut plain = file.clone();
        plain[0x40..0x44].copy_from_slice(&[0; 4]);
        assert!(!has_rich_header(&plain));
        for cut in 0..file.len() {
            let _ = has_rich_header(&file[..cut]);
            let _ = linker_major(&file[..cut]);
        }
    }

    #[test]
    fn substring_search() {
        assert!(find(b"xxGGCC: (GNU) 14", b"GCC: ("));
        assert!(!find(b"xxGCC: ", b"GCC: ("));
        assert!(!find(b"", b"GCC: ("));
        assert!(find(b"MMingw-w64 runtime failure:", b"Mingw-w64 runtime failure"));
    }
}
