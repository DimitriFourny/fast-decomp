//! The PDB reader on a PDB written by the test (MSF 7.00 with an information stream, a DBI
//! stream with a module and a section headers stream, public and global symbols, a procedure
//! with two parameters, and the TPI records of its type), on mutants of it, and, with
//! `FD_CORPUS`, on the corpus PDBs and their mutants.

use std::time::{Duration, Instant};

use fd_names::debug::ParamClass;
use fd_names::pdb::{self, PdbError};

const BLOCK: usize = 512;
const GUID: [u8; 16] = *b"0123456789abcdef";
const BASE: u64 = 0x1_4000_0000;

fn record(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut r = Vec::new();
    r.extend_from_slice(&((body.len() + 2) as u16).to_le_bytes());
    r.extend_from_slice(&kind.to_le_bytes());
    r.extend_from_slice(body);
    r
}

fn u16s(v: &[u16]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// An MSF file holding `streams`.
fn msf(streams: &[Vec<u8>]) -> Vec<u8> {
    // Block 0: superblock; 1 and 2: free block maps; then the streams, the directory, and the
    // block listing the directory's blocks.
    let mut blocks: Vec<Vec<u8>> = vec![Vec::new(); 3];
    let mut lists = Vec::new();
    for s in streams {
        let mut list = Vec::new();
        for chunk in s.chunks(BLOCK) {
            list.push(blocks.len() as u32);
            blocks.push(chunk.to_vec());
        }
        lists.push(list);
    }
    let mut directory = u32s(&[streams.len() as u32]);
    for s in streams {
        directory.extend(u32s(&[s.len() as u32]));
    }
    for list in &lists {
        directory.extend(u32s(list));
    }
    let mut dir_blocks = Vec::new();
    for chunk in directory.chunks(BLOCK) {
        dir_blocks.push(blocks.len() as u32);
        blocks.push(chunk.to_vec());
    }
    let map = blocks.len() as u32;
    blocks.push(u32s(&dir_blocks));
    let mut superblock = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0".to_vec();
    superblock.extend(u32s(&[BLOCK as u32, 1, blocks.len() as u32, directory.len() as u32, 0, map]));
    blocks[0] = superblock;
    let mut out = Vec::new();
    for mut b in blocks {
        b.resize(BLOCK, 0);
        out.extend(b);
    }
    out
}

/// A PDB naming `add(int a, char *s)` at `.text+0x10` and two data objects, with age 3 in
/// both the information and the DBI stream.
fn sample_pdb() -> Vec<u8> {
    sample_pdb_aged(3)
}

/// The sample with the information stream's age `info_age` (the DBI stream's stays 3).
fn sample_pdb_aged(info_age: u32) -> Vec<u8> {
    let mut info = u32s(&[20000404, 0x5f5e_1000, info_age]);
    info.extend_from_slice(&GUID);

    let mut types = record(0x1201, &u32s(&[2, 0x0074, 0x0670]));
    let mut proc_type = u32s(&[0x0074]);
    proc_type.extend_from_slice(&[0, 0]);
    proc_type.extend(u16s(&[2]));
    proc_type.extend(u32s(&[0x1000]));
    types.extend(record(0x1008, &proc_type));
    let mut tpi = u32s(&[20040203, 56, 0x1000, 0x1002, types.len() as u32]);
    tpi.resize(56, 0);
    tpi.extend(types);
    let mut ipi = u32s(&[20040203, 56, 0x1000, 0x1000, 0]);
    ipi.resize(56, 0);

    let mut module = u32s(&[4]);
    let mut gproc = u32s(&[0, 0, 0, 0x20, 0, 0, 0x1001, 0x10]);
    gproc.extend(u16s(&[1]));
    gproc.push(0);
    gproc.extend_from_slice(b"add\0");
    module.extend(record(0x1110, &gproc));
    let mut local = u32s(&[0x0074]);
    local.extend(u16s(&[1]));
    local.extend_from_slice(b"a\0");
    module.extend(record(0x113e, &local));
    let mut local = u32s(&[0x0670]);
    local.extend(u16s(&[1]));
    local.extend_from_slice(b"s\0");
    module.extend(record(0x113e, &local));
    // A local that is not a parameter, and an inline site whose parameters are not the
    // procedure's.
    let mut local = u32s(&[0x0074]);
    local.extend(u16s(&[0]));
    local.extend_from_slice(b"tmp\0");
    module.extend(record(0x113e, &local));
    module.extend(record(0x114d, &u32s(&[0, 0, 0])));
    let mut inlined = u32s(&[0x0074]);
    inlined.extend(u16s(&[1]));
    inlined.extend_from_slice(b"x\0");
    module.extend(record(0x113e, &inlined));
    module.extend(record(0x114e, &[]));
    module.extend(record(0x0006, &[]));

    let mut symbols = Vec::new();
    let public = |flags: u32, offset: u32, segment: u16, name: &str| {
        let mut b = u32s(&[flags, offset]);
        b.extend(u16s(&[segment]));
        b.extend_from_slice(name.as_bytes());
        b.push(0);
        record(0x110e, &b)
    };
    symbols.extend(public(2, 0x10, 1, "add"));
    symbols.extend(public(0, 0x8, 2, "counter"));
    let mut gdata = u32s(&[0x0074, 0x10]);
    gdata.extend(u16s(&[2]));
    gdata.extend_from_slice(b"table\0");
    symbols.extend(record(0x110d, &gdata));

    let mut sections = Vec::new();
    for (name, rva) in [(".text", 0x1000u32), (".data", 0x3000)] {
        let mut h = name.as_bytes().to_vec();
        h.resize(8, 0);
        h.extend(u32s(&[0x100, rva]));
        h.resize(40, 0);
        sections.extend(h);
    }

    // Streams: 0 old directory, 1 information, 2 TPI, 3 DBI, 4 IPI, 5 symbols, 6 sections, 7
    // module.
    let mut modinfo = vec![0u8; 64];
    modinfo[34..36].copy_from_slice(&7u16.to_le_bytes());
    modinfo[36..40].copy_from_slice(&(module.len() as u32).to_le_bytes());
    modinfo.extend_from_slice(b"mod.obj\0mod.obj\0");
    while !modinfo.len().is_multiple_of(4) {
        modinfo.push(0);
    }
    let mut optional = vec![u16::MAX; 11];
    optional[5] = 6;
    let optional = u16s(&optional);
    let mut dbi = u32s(&[u32::MAX, 19990903, 3]);
    dbi.extend(u16s(&[0, 0, 0, 0, 5, 0]));
    dbi.extend(u32s(&[modinfo.len() as u32, 0, 0, 0, 0, 0, optional.len() as u32, 0]));
    dbi.extend(u16s(&[0, 0x8664]));
    dbi.extend(u32s(&[0]));
    assert_eq!(dbi.len(), 64);
    dbi.extend(modinfo);
    dbi.extend(optional);
    msf(&[Vec::new(), info, tpi, dbi, ipi, symbols, sections, module])
}

#[test]
fn reads_names_parameters_and_identity() {
    let data = sample_pdb();
    assert_eq!(pdb::identity(&data), Ok(pdb::PdbIdentity { guid: GUID, age: 3, dbi_age: Some(3) }));
    let (id, info) = pdb::read(&data, BASE, &[]).expect("the sample is a PDB");
    assert_eq!(id.age, 3);
    assert_eq!(info.functions.len(), 1, "{:?}", info.functions);
    let add = &info.functions[0];
    assert_eq!(
        (add.va, add.name.as_str(), add.ret.as_str(), add.variadic),
        (BASE + 0x1010, "add", "int", false)
    );
    let params = add.params.as_ref().expect("parameters");
    let got: Vec<(&str, &str, ParamClass)> =
        params.iter().map(|p| (p.name.as_str(), p.ty.as_str(), p.class)).collect();
    assert_eq!(got, [("a", "int", ParamClass::Int), ("s", "char*", ParamClass::Int)]);
    let data: Vec<(u64, &str)> = info.data.iter().map(|d| (d.va, d.name.as_str())).collect();
    assert_eq!(data, [(BASE + 0x3008, "counter"), (BASE + 0x3010, "table")]);
}

/// A PDB rewritten after the link (Microsoft's symbol server: `vcruntime140.amd64.pdb` has
/// information-stream age 7, DBI age 1, for an image whose record says 1) matches by the DBI
/// stream's age, as the debuggers match it.
#[test]
fn the_dbi_age_decides_the_match() {
    let id = pdb::identity(&sample_pdb_aged(7)).expect("a PDB");
    assert_eq!(id, pdb::PdbIdentity { guid: GUID, age: 7, dbi_age: Some(3) });
    assert!(id.matches(&GUID, 3));
    assert!(!id.matches(&GUID, 7), "the information stream's age is not the image's");
    let mut other = GUID;
    other[0] ^= 1;
    assert!(!id.matches(&other, 3));
    let (read_id, _) = pdb::read(&sample_pdb_aged(7), BASE, &[]).expect("a PDB");
    assert_eq!(read_id, id);
}

/// The GUID as Windows and symbol servers write it: the first three fields little-endian
/// (`info` printed the bytes in file order before).
#[test]
fn guid_text_is_the_windows_form() {
    let bytes = [
        0x50, 0x8e, 0x2e, 0x8d, 0x5b, 0x71, 0xd5, 0x4c, 0x90, 0x13, 0x5d, 0x99, 0xe9, 0xeb, 0x71, 0x09,
    ];
    assert_eq!(pdb::guid_text(&bytes), "8D2E8E50-715B-4CD5-9013-5D99E9EB7109");
}

#[test]
fn not_a_pdb_is_an_error() {
    assert_eq!(pdb::read(b"MZ", BASE, &[]).err(), Some(PdbError::NotPdb));
    let mut data = sample_pdb();
    data.truncate(BLOCK + 10);
    assert!(pdb::read(&data, BASE, &[]).is_err());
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

fn mutants(original: &[u8], rounds: usize, seed: u64) -> (Duration, usize) {
    let mut rng = Rng(seed);
    let mut worst = Duration::ZERO;
    let mut read = 0;
    for _ in 0..rounds {
        let mut b = original.to_vec();
        let at = |rng: &mut Rng, len: usize| (rng.next() as usize) % len.max(1);
        match rng.next() % 5 {
            0 => {
                let n = at(&mut rng, b.len());
                b.truncate(n);
            }
            1 => {
                for _ in 0..1 + rng.next() % 8 {
                    let i = at(&mut rng, b.len());
                    b[i] = rng.next() as u8;
                }
            }
            2 => {
                let i = at(&mut rng, b.len() / 4) * 4;
                b[i..i + 4].copy_from_slice(&[0xff; 4]);
            }
            3 => {
                let i = at(&mut rng, b.len().min(4 * BLOCK));
                b[i] ^= 1 << (rng.next() % 8);
            }
            _ => {
                let i = at(&mut rng, b.len() / 4) * 4;
                let v = (rng.next() % 0x1_0000) as u32;
                b[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        let clock = Instant::now();
        let result = pdb::read(&b, BASE, &[0x1000]);
        let time = clock.elapsed();
        assert!(time < Duration::from_millis(500), "a mutant took {time:?}");
        worst = worst.max(time);
        if let Ok((_, info)) = result {
            read += 1;
            assert!(info.functions.windows(2).all(|w| w[0].va < w[1].va));
        }
    }
    (worst, read)
}

#[test]
fn mutated_pdbs_are_refused_or_read() {
    let (worst, read) = mutants(&sample_pdb(), 20_000, 0x2545_f491_4f6c_dd1d);
    println!("20000 mutants of the sample: {read} read, worst {worst:?}");
}

#[test]
fn corpus_pdbs() {
    let Ok(corpus) = std::env::var("FD_CORPUS") else {
        println!("FD_CORPUS is not set: corpus PDBs skipped");
        return;
    };
    for name in ["sqlite-pe-O2", "lua-pe-O2"] {
        let path = std::path::Path::new(&corpus).join("bin/pdb").join(format!("{name}.pdb"));
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let (_, info) = pdb::read(&data, BASE, &[]).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(info.functions.len() > 800, "{name}: {} functions", info.functions.len());
        let (worst, read) = mutants(&data, 2_000, 0x9e37_79b9_7f4a_7c15);
        println!(
            "{name}: {} functions, {} data; 2000 mutants: {read} read, worst {worst:?}",
            info.functions.len(),
            info.data.len()
        );
    }
}
