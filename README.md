# fast-decomp

A static decompiler in Rust, built to decompile whole programs the size of a game quickly, so that they
can be read and modded. It continues [open-decomp](https://github.com/DimitriFourny/open-decomp) with
two priorities, in this order: the output is **valid** (it never states what the machine code does not
do), and the tool is **fast** (whole-program, parallel, no cache needed).

Status: early development. Targets: x86-64 PE and ELF first, AArch64 Mach-O after.

- [Design](docs/DESIGN.md): goals, architecture, crate contracts, premises, validity checks.

```sh
cargo build --release
cargo test
```

License: [MIT](LICENSE).
