# fast-decomp

A static decompiler in Rust, built to decompile whole programs the size of a game quickly, so that they
can be read and modded. It continues [open-decomp](https://github.com/DimitriFourny/open-decomp) with
two priorities, in this order: the output is **valid** (it never states what the machine code does not
do), and the tool is **fast** (whole-program, parallel, no cache needed).

Status: early development. Targets: x86-64 PE and ELF first, AArch64 Mach-O after.

- [Design](docs/DESIGN.md): goals, architecture, crate contracts, premises, validity checks.
- [Status](docs/STATUS.md): what the pipeline does on the test corpus, measured.

```sh
cargo build --release
cargo test
```

## Usage

What works today, on x86-64 ELF and PE images: loading, function discovery, lifting, SSA and
simplification, stack-frame analysis, function interfaces (callee summaries, library prototypes:
parameters, call arguments and results, each proven or marked `likely`), control-flow
structuring, C-like output, and a whole-program parallel driver. Mach-O arm64 images can be
inspected with `info` only.

```sh
fast-decomp info ./app                                  # format, sections, imports, hints, debug pointers
fast-decomp functions ./app --name parse                # address, size, instructions, name, flags
fast-decomp disasm ./app --function main                # blocks, instructions, edges
fast-decomp ir ./app --address 0x401230 --stage lifted  # IR at a stage (lifted, ssa, opt)
fast-decomp decompile ./app --function main             # one function to stdout
fast-decomp export ./app --out ./app-decomp --jobs 6    # one file per function + index.tsv
fast-decomp bench ./app                                 # time per stage, functions/s, peak RSS
fast-decomp selfcheck ./app --sample 2000               # every checker after every stage
```

Speed on a 6-core VM: SQLite (1,646 functions) exports in about 0.25 s; the Godot editor (133 MB,
137,813 functions) in about 25 s with 0.9 GB peak memory (measured on a shared, loaded machine). See [docs/CLI.md](docs/CLI.md) for every
command and option.

License: [MIT](LICENSE).
