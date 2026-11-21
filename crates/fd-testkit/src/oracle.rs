//! A second opinion on decoding: `objdump -d -M intel`, parsed into structured lines.
//!
//! For tests that cross-check instruction lengths, mnemonics or function boundaries against
//! binutils. x86-64 only (ELF and PE files, or raw bytes).

use std::fmt;
use std::path::Path;
use std::process::Command;

use crate::cc::{scratch_dir, unique_name};

/// One disassembled instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisasmLine {
    pub addr: u64,
    pub bytes: Vec<u8>,
    /// objdump's Intel-syntax text with runs of white space collapsed: `mov rbp,rsp`,
    /// `call 401020 <helper>`, `(bad)`.
    pub text: String,
}

#[derive(Debug)]
pub enum OracleError {
    /// `objdump` could not be started (not installed).
    NoObjdump(std::io::Error),
    /// objdump ran and failed; its diagnostics.
    Failed(String),
    Io(std::io::Error),
}

impl fmt::Display for OracleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OracleError::NoObjdump(e) => write!(f, "cannot run objdump: {e}"),
            OracleError::Failed(stderr) => write!(f, "objdump failed:\n{stderr}"),
            OracleError::Io(e) => write!(f, "objdump input: {e}"),
        }
    }
}

impl std::error::Error for OracleError {}

/// Whether `objdump` is installed. Tests using the oracle should print a notice and return when
/// it is not.
pub fn objdump_available() -> bool {
    Command::new("objdump").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// Parses objdump's listing. Instruction lines look like
/// `  401000:<TAB>48 89 e5<spaces><TAB>mov    rbp,rsp`; everything else (headers, symbol labels,
/// blank lines) is skipped.
fn parse(listing: &str) -> Vec<DisasmLine> {
    let mut lines = Vec::new();
    for line in listing.lines() {
        let mut fields = line.split('\t');
        let (Some(addr), Some(hex)) = (fields.next(), fields.next()) else { continue };
        let Some(addr) = addr.trim().strip_suffix(':') else { continue };
        let Ok(addr) = u64::from_str_radix(addr, 16) else { continue };
        let bytes: Result<Vec<u8>, _> = hex.split_whitespace().map(|b| u8::from_str_radix(b, 16)).collect();
        let Ok(bytes) = bytes else { continue };
        if bytes.is_empty() {
            continue;
        }
        let text = fields.next().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(DisasmLine { addr, bytes, text });
    }
    lines
}

fn run(args: &[&str], file: &Path) -> Result<Vec<DisasmLine>, OracleError> {
    // -w and --insn-width keep every instruction on one line; -z keeps runs of zero bytes.
    let output = Command::new("objdump")
        .args(["-M", "intel", "-w", "-z", "--insn-width=15"])
        .args(args)
        .arg(file)
        .output()
        .map_err(OracleError::NoObjdump)?;
    if !output.status.success() {
        return Err(OracleError::Failed(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    Ok(parse(&String::from_utf8_lossy(&output.stdout)))
}

/// Disassembles the virtual address range `start..end` of an x86-64 ELF or PE file (only bytes
/// in code sections are listed).
pub fn disasm_file(path: &Path, start: u64, end: u64) -> Result<Vec<DisasmLine>, OracleError> {
    let (start, end) = (format!("--start-address={start:#x}"), format!("--stop-address={end:#x}"));
    run(&["-d", &start, &end], path)
}

/// Disassembles raw x86-64 code as if it were loaded at `va`.
pub fn disasm_bytes(bytes: &[u8], va: u64) -> Result<Vec<DisasmLine>, OracleError> {
    let dir = scratch_dir().join("objdump");
    std::fs::create_dir_all(&dir).map_err(OracleError::Io)?;
    let file = dir.join(unique_name("code.bin"));
    std::fs::write(&file, bytes).map_err(OracleError::Io)?;
    let vma = format!("--adjust-vma={va:#x}");
    let result = run(&["-D", "-b", "binary", "-m", "i386:x86-64", &vma], &file);
    let _ = std::fs::remove_file(&file);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_instruction_lines_only() {
        let listing = "\n/tmp/a.out:     file format elf64-x86-64\n\n\nDisassembly of section .text:\n\n\
            0000000000401000 <main>:\n\
            \x20 401000:\t48 89 e5                                     \tmov    rbp,rsp\n\
            \x20 401003:\te8 18 00 00 00                               \tcall   401020 <helper>\n\
            \x20 401008:\t48 8b 05 f1 2f 00 00                         \tmov    rax,QWORD PTR [rip+0x2ff1]        # 404000 <x>\n\
            \x20 40100f:\tc3                                           \tret\n\
            \x20 401010:\t06                                           \t(bad)\n";
        let lines = parse(listing);
        assert_eq!(lines.len(), 5);
        assert_eq!(
            lines[0],
            DisasmLine { addr: 0x401000, bytes: vec![0x48, 0x89, 0xE5], text: "mov rbp,rsp".into() }
        );
        assert_eq!(lines[1].text, "call 401020 <helper>");
        assert_eq!(lines[2].text, "mov rax,QWORD PTR [rip+0x2ff1] # 404000 <x>");
        assert_eq!((lines[3].addr, &lines[3].bytes[..]), (0x40100F, &[0xC3][..]));
        assert_eq!(lines[4].text, "(bad)");
    }
}
