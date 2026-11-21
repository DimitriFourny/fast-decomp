//! Corpus enumeration, C fixtures and the objdump oracle.

use std::process::Command;

use fd_testkit::cc::{CompileError, cc_available, compile_c, scratch_dir};
use fd_testkit::corpus::{Target, Tier, binaries, binaries_for};
use fd_testkit::generate::Generator;
use fd_testkit::iced_x86::Code;
use fd_testkit::oracle::{disasm_bytes, disasm_file, objdump_available};
use fd_testkit::{Layout, skip_without_corpus, x86};

const FIXTURE: &str = r#"
int square(int x) { return x * x; }
int main(void) { return square(6) + 6; }
"#;

fn host_is_x86_64_linux() -> bool {
    cfg!(all(target_os = "linux", target_arch = "x86_64"))
}

#[test]
fn corpus_binaries_are_enumerated_by_target_and_tier() {
    let corpus = skip_without_corpus!();
    let all = binaries(&corpus);
    assert!(!all.is_empty(), "no binaries under {}", corpus.display());
    assert!(
        all.windows(2).all(|w| (w[0].tier, &w[0].name) < (w[1].tier, &w[1].name)),
        "sorted, no duplicates"
    );
    let find =
        |name: &str| all.iter().find(|b| b.name == name).unwrap_or_else(|| panic!("{name} is missing"));
    assert_eq!((find("sqlite-gcc-O2").tier, find("sqlite-gcc-O2").target), (Tier::Bin, Target::ElfX64));
    assert_eq!((find("sqlite-pe-O2.exe").tier, find("sqlite-pe-O2.exe").target), (Tier::Bin, Target::PeX64));
    assert_eq!(find("sqlite-macho-arm64-O2").target, Target::MachoArm64);
    assert_eq!((find("m-gcc-O2").tier, find("m-gcc-O2").target), (Tier::Small, Target::ElfX64));
    assert_eq!(find("m-pe-O2.exe").target, Target::PeX64);
    assert_eq!(find("m-macho-arm64-O2").target, Target::MachoArm64);
    // Sources, headers and directories are not binaries.
    assert!(all.iter().all(|b| !b.name.ends_with(".c") && !b.name.ends_with(".h") && b.path.is_file()));
    let small_elf = binaries_for(&corpus, Target::ElfX64, &[Tier::Small]);
    assert!(small_elf.iter().all(|b| b.tier == Tier::Small && b.target == Target::ElfX64));
    assert!(small_elf.iter().any(|b| b.name == "m-gcc-O0"));
    for b in &all {
        println!("{:5} {:10?} {}", b.tier.dir_name(), b.target, b.name);
    }
}

#[test]
fn c_fixtures_are_compiled_once_and_run() {
    if !cc_available() {
        eprintln!("skipped: no host C compiler (`cc`)");
        return;
    }
    let exe = compile_c(FIXTURE, &["-O1"]).unwrap();
    assert!(exe.starts_with(scratch_dir()), "{} is outside the scratch directory", exe.display());
    assert!(exe.parent().unwrap().join("src.c").is_file());
    let modified = std::fs::metadata(&exe).unwrap().modified().unwrap();
    assert_eq!(compile_c(FIXTURE, &["-O1"]).unwrap(), exe, "same source and flags: same file");
    assert_eq!(
        std::fs::metadata(&exe).unwrap().modified().unwrap(),
        modified,
        "the cache hit must not recompile"
    );
    assert_ne!(compile_c(FIXTURE, &["-O2"]).unwrap(), exe, "the flags are part of the key");
    assert_ne!(compile_c(&format!("{FIXTURE}\n"), &["-O1"]).unwrap(), exe, "the source is the key");
    if host_is_x86_64_linux() {
        assert_eq!(Command::new(&exe).status().unwrap().code(), Some(42));
        assert_eq!(fd_testkit::corpus::detect_target(&std::fs::read(&exe).unwrap()), Some(Target::ElfX64));
    }
    match compile_c("int main(void) { return undeclared; }", &[]) {
        Err(CompileError::Failed(stderr)) => assert!(stderr.contains("undeclared"), "{stderr}"),
        other => panic!("expected a compile error, got {other:?}"),
    }
}

#[test]
fn objdump_and_iced_agree_on_a_compiled_function() {
    if !cc_available() || !objdump_available() || !host_is_x86_64_linux() {
        eprintln!("skipped: needs `cc` and `objdump` on an x86-64 Linux host");
        return;
    }
    let exe = compile_c(FIXTURE, &["-O1", "-static-pie"]).or_else(|_| compile_c(FIXTURE, &["-O1"])).unwrap();
    let image = std::fs::read(&exe).unwrap();
    // e_entry of the ELF header.
    let entry = u64::from_le_bytes(image[24..32].try_into().unwrap());
    let lines = disasm_file(&exe, entry, entry + 48).unwrap();
    assert!(lines.len() >= 5, "{lines:?}");
    assert_eq!(lines[0].addr, entry);
    let mut next = entry;
    for line in &lines {
        assert_eq!(line.addr, next, "lines are contiguous");
        let decoded = x86::decode(&line.bytes, line.addr);
        assert_eq!(decoded.len(), line.bytes.len(), "iced and objdump disagree on the length of {line:?}");
        // objdump may print prefixes first (`addr32 call ...`): look for iced's mnemonic among
        // its words.
        let ours = x86::format(&decoded);
        let mnemonic = ours.split(' ').next().unwrap();
        assert!(line.text.split(' ').any(|word| word == mnemonic), "{ours} vs {}", line.text);
        next += line.bytes.len() as u64;
    }
    assert!(disasm_file(std::path::Path::new("/nonexistent/file"), 0, 16).is_err());
}

#[test]
fn objdump_agrees_with_the_generator_on_instruction_lengths() {
    if !objdump_available() {
        eprintln!("skipped: objdump is not installed");
        return;
    }
    let generator = Generator::new(Layout::default(), 77);
    let codes = [
        Code::Add_rm64_r64,
        Code::Mov_r32_rm32,
        Code::Lea_r64_m,
        Code::Movzx_r32_rm8,
        Code::Imul_r64_rm64_imm32,
        Code::Cmp_rm8_imm8,
        Code::Push_r64,
        Code::Jne_rel32_64,
        Code::Call_rm64,
        Code::Shl_rm32_imm8,
        Code::Cmovae_r32_rm32,
        Code::Movaps_xmm_xmmm128,
        Code::Addsd_xmm_xmmm64,
        Code::Pshufd_xmm_xmmm128_imm8,
        Code::Cvttsd2si_r64_xmmm64,
        Code::Movsb_m8_m8,
    ];
    let base = generator.layout().rip();
    let mut blob = Vec::new();
    let mut expected = Vec::new();
    for code in codes {
        for instance in generator.instances(code, 18).unwrap() {
            // Re-encode at the position in the blob so RIP-relative operands stay meaningful.
            expected.push((
                base + blob.len() as u64,
                instance.bytes.len(),
                x86::format(&instance.instruction),
            ));
            blob.extend_from_slice(&instance.bytes);
        }
    }
    let lines = disasm_bytes(&blob, base).unwrap();
    assert_eq!(lines.len(), expected.len(), "objdump split the bytes differently");
    for (line, (addr, len, text)) in lines.iter().zip(&expected) {
        assert_eq!((line.addr, line.bytes.len()), (*addr, *len), "iced: {text}; objdump: {}", line.text);
        assert_ne!(line.text, "(bad)", "objdump rejects {text}");
    }
    assert_eq!(lines.iter().map(|l| l.bytes.len()).sum::<usize>(), blob.len());
}
