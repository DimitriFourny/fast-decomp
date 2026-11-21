# fast-decomp: the command-line tool

`crates/fd-cli` builds the `fast-decomp` binary on top of `fd-pipeline` ([PIPELINE.md](PIPELINE.md)).
Arguments are parsed by hand (eight commands with a few flags each; no dependency).

```sh
cargo build --release -p fd-cli          # target/release/fast-decomp
fast-decomp --help                       # the commands
fast-decomp export --help                # one command
```

General form: `fast-decomp COMMAND FILE [OPTIONS]`; options may come before or after `FILE`,
`--flag value` and `--flag=value` are both accepted. Addresses are hexadecimal with `0x` or
decimal. Every command that discovers functions takes `--jobs N` (worker threads; default one per
CPU). Nothing is interactive.

**Exit codes**: 0 success; 1 the command ran and found problems (an internal error or a
verification failure in `decompile`, `export`, `bench` or `selfcheck`, or an output it could not
write); 2 bad usage or an input that cannot be processed. Errors go to standard error as
`fast-decomp: <file>: <what>`, for example `unsupported file: ELF32 (ARM) (supported: PE32+
x86-64, ELF64 x86-64, Mach-O 64 arm64)` or `unsupported architecture: function discovery handles
x86-64 only, the image is Aarch64`.

**Function selection** (`disasm`, `ir`, `decompile`): `--function NAME` is the exact display name
(the symbol or export name, the import name of an import thunk, or `sub_<hex>` for a function
without a name; case-sensitive). When no function has the name, the error lists up to ten
functions whose name contains it; when several do, it lists their addresses (use `--address`).
`--address VA` is the entry or any address inside the function.

## info

Format, architecture, ABI, image base, entry points, sections, imports per library, exports,
symbols, function hints by source, debug pointers (PDB, build id, debuglink, Mach-O UUID, DWARF),
loader warnings; for x86-64 images also the discovery counters.

```
$ fast-decomp info bin/sqlite-gcc-O2
format       Elf, X86_64, ABI SysV
image base   0x0
file size    1220648 bytes
entry        0xa570 (Main)
...
imports      68 from 1 libraries
  libc.so.6: 65
  (no library recorded): 3
symbols      1857
hints        Symbol 1637, EhFrame 1633
build id     12931876ed5d567fbe715cf7e260292faa64f180

functions    1646 (0 noreturn, 42 import thunks), 46340 blocks, 214508 instructions
jump tables  48 (0 with a heuristic bound); unresolved indirect jumps 55
```

Mach-O arm64 images are described; their functions are not discovered yet.

## functions

`functions FILE [--name SUBSTR] [--json]`: every function by address: address, size (bytes of
code in its blocks), instructions, name, flags (`noreturn`, `import-thunk`, `invalid-code`,
`unknown-flow`, `unresolved-jump`, `dangling-exit`, `unproven-table`, `overlaps-other`). `--name`
keeps names containing `SUBSTR`, case-insensitive.

```
$ fast-decomp functions bin/sqlite-gcc-O2 --name sqlite3_open
address	size	instructions	name	flags
0xb0170	12	3	sqlite3_open
0xb0180	5	1	sqlite3_open_v2
0xb0190	355	100	sqlite3_open16
$ fast-decomp functions small/m-gcc-O2 --json --name abort
[
  {
    "address": "0x1030",
    "size": 6,
    "instructions": 1,
    "name": "abort",
    "flags": [
      "noreturn",
      "import-thunk"
    ]
  }
]
```

## disasm

`disasm FILE (--function NAME | --address VA)`: one paragraph per basic block with its address
range, its instructions (bytes and Intel syntax, call targets named), how it ends and its
successor edges.

```
$ fast-decomp disasm small/m-gcc-O2 --function classify
; classify @ 0x15e0

block 0x15e0 .. 0x15e5:
  0x15e0  83ff32                  cmp     edi,32h
  0x15e3  7f1b                    jg      short 0000000000001600h
  end: conditional jump
  -> 0x1600 (taken) 0x15e5 (not-taken)
...
```

## ir

`ir FILE (--function NAME | --address VA) [--stage lifted|ssa|opt] [--addresses]`: the IR of one
function in `fd-ir`'s text form ([IR.md](IR.md) section 5): `lifted` (register form), `ssa` (after
SSA construction), `opt` (default, after simplification). `--addresses` keeps the `; @0x…`
provenance of every instruction.

```
$ fast-decomp ir small/m-gcc-O2 --function smod7
func @0x1840 isa=x86-64 form=ssa {
b0:
  v0:64 = entryreg rdi
  ...
  v12:32 = sdiv v10, v11
  ...
  return [rax=v16, rdx=v14, xmm0=v2, xmm1=v3, rbx=v4, rbp=v5, r12=v6, r13=v7, r14=v8, r15=v9, rsp=v18]
}
```

## decompile

`decompile FILE (--function NAME | --address VA) [--verify] [--seeds N] [--addresses]`: one
function to standard output, exactly the text `export` writes for it. Today the body is the
optimized IR under a C comment header (`fd-emit` is not integrated yet):

```
$ fast-decomp decompile bin/sqlite-gcc-O2 --function sqlite3_open16
/* sqlite3_open16 @ 0xb0190
 * 355 bytes, 21 blocks, 100 instructions; found by Symbol (High confidence); state ok
 * calls:
 *   0xb01d3 sqlite3Malloc
 *   0xb0219 sqlite3VdbeMemSetStr
 *   ...
 * structure: 10 ifs, 0 switches, 0 loops, 4 gotos, 2 labels
 * body: optimized IR (SSA form)
 */
func @0xb0190 isa=x86-64 form=ssa {
...
```

`--verify` runs every checker after every stage (see `selfcheck`); a failure is listed in the
header's diagnostics, the state is `verify-failed` and the exit code 1.

## export

`export FILE --out PATH [--single-file] [--name SUBSTR] [--verify] [--seeds N] [--addresses]`:
every function (or those whose name contains `SUBSTR`, case-insensitive).

- Default: `PATH` is a directory receiving `functions/<bucket>/<address>_<name>.c` (bucket = the
  address shifted right by 16, in hex: 64 KiB of address space per directory), `index.tsv`
  (`address size name state file`, by address) and `diagnostics.tsv` (`function address severity
  code message`; discovery's diagnostics have function `-`). Exporting into an earlier export
  replaces its `functions/` tree; a non-empty directory without `index.tsv` is refused.
- `--single-file`: `PATH` is one `.c` file with every function in address order.

A summary line goes to standard error:

```
$ fast-decomp export big/godot-win64.exe --out godot --jobs 6
fast-decomp: 138419 functions in 14.20 s (11513 functions/s), 1659868893 bytes written, peak RSS 674 MB; 0 internal errors, 0 verify failures, 0 size cut-offs
```

The files are byte-identical for any `--jobs`.

## bench

`bench FILE [--jobs N] [--repeat N] [--json]`: load, discovery and every function into a null
sink; prints the wall time per phase, the thread time per stage and of the driver, the critical
path, the process CPU time, functions/s, machine instructions/s, peak RSS, output size, and the
counters of what was not understood. `--repeat N` reports the fastest of N complete runs. `--json`
prints the same as one JSON object (the input of `scripts/status.py`, which generates
[STATUS.md](STATUS.md)).

```
$ fast-decomp bench bin/sqlite-gcc-O2 --jobs 6 --repeat 3
bin/sqlite-gcc-O2
functions 1646  (ok 1646, size-cutoff 0, verify-failed 0, internal-error 0)
code 850670 bytes, 46340 blocks, 214508 machine instructions (214508 exact, 0 intrinsic, 0 unknown)
IR instructions: 751149 lifted (3.50/insn), 793830 SSA (3.70), 613087 optimized (2.86)

phase                 wall ms
load                      0.5
discover                 16.4
schedule                  0.4
functions               150.8   (6 threads)
finish                    2.6

stage          thread ms   share
graph                8.5    1.0%
lift                71.0    8.7%
optimize           387.3   47.5%
structure           69.8    8.6%
emit               276.6   33.9%
verify               0.0    0.0%
driver               2.1    0.3%
critical path 120.3 ms (longest call chain, each function with all its stages)
process CPU time during the function phase: 662.9 ms
...
not understood: 0 unlifted instructions, 55 unresolved indirect jumps, 0 unknown block ends, 0 unproven jump tables, ...
```

## selfcheck

`selfcheck FILE [--sample N] [--seeds N]`: the checked pipeline over every function, or over a
deterministic sample of N (the functions with the smallest hash of their address): the IR
verifier after lifting, after SSA construction and after simplification; the equivalence of the
lifted and the optimized IR in the interpreter on `--seeds` random states (default 4; V3); the
region-tree verifier. Prints each failing function with its diagnostics, then a summary and
`PASS` or `FAIL`; exit code 1 on any failure or internal error.

```
$ fast-decomp selfcheck big/godot-win64.exe --sample 20000 --jobs 6
selfcheck big/godot-win64.exe: 20000 functions checked (2745089 machine instructions), 20000 passed, 0 verify failures, 0 internal errors, 0 size cut-offs; 5.09 s
PASS
```
