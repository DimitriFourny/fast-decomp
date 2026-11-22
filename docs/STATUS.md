# Status

The project dashboard: what the whole pipeline does on the corpus today. The tables are
generated; regenerate them after every merge with

```sh
python3 scripts/status.py --write docs/STATUS.md \
    $FD_CORPUS/small/m-gcc-O2 $FD_CORPUS/small/m-pe-O2.exe $FD_CORPUS/small/cpp-gcc-O2 \
    $FD_CORPUS/bin/sqlite-gcc-O2 $FD_CORPUS/bin/sqlite-clang-O2 $FD_CORPUS/bin/sqlite-pe-O2.exe \
    $FD_CORPUS/bin/lua-gcc-O2 $FD_CORPUS/bin/lua-pe-O2.exe $FD_CORPUS/bin/minigzip-gcc-O2 \
    $FD_CORPUS/big/godot-win64.exe $FD_CORPUS/big/node
```

(files under `big/` run through `tools/heavy -m 6G`). Everything outside the markers is written by
hand.

Pipeline today: load → discover → lift → SSA + simplification → stack analysis (`fd-analysis`:
frame promotion, saved registers, canaries, re-simplification) → structuring → **C text**
(`fd-emit`, raw presentation: no parameter, result or call facts yet) under a comment header.
"emit" below is the header plus `fd_emit::emit`. Machine: the shared 6-core development VM; other
agents were building during the measurements, so times are upper bounds. The tables below were
regenerated on 2026-11-22 while the corpus test suite ran alongside (load average about 11 on 6
cores): the small and `bin/` times are 2 to 3 times what a quiet machine gives (sqlite-gcc-O2
exports in 0.27 s quiet).

<!-- status:begin -->
Speed (`fast-decomp bench --json --jobs 6`, one run each; times in ms, wall unless noted):

| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / analyze / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 34 | 697 | 0.2 | 1.8 | 7.8 | 9.8 | 2.3 / 1.2 / 0.7 / 0.3 / 1.4 | 0.1 | 4,361 | 0.09 | 9 MB |
| `small/m-pe-O2.exe` | 561 | 41,053 | 0.1 | 10.1 | 54.3 | 65.7 | 21.6 / 91.6 / 72.9 / 14.1 / 69.6 | 0.5 | 10,327 | 0.76 | 23 MB |
| `small/cpp-gcc-O2` | 67 | 1,669 | 0.1 | 6.1 | 11.8 | 18.3 | 0.7 / 2.7 / 1.6 / 0.5 / 9.9 | 0.1 | 5,688 | 0.14 | 10 MB |
| `bin/sqlite-gcc-O2` | 1,646 | 214,508 | 0.9 | 57.1 | 396.9 | 463.1 | 125.3 / 704.5 / 393.4 / 115.8 / 540.5 | 1.7 | 4,147 | 0.54 | 66 MB |
| `bin/sqlite-clang-O2` | 1,640 | 254,272 | 0.7 | 39.8 | 441.0 | 486.0 | 187.0 / 788.3 / 579.1 / 67.2 / 616.2 | 1.9 | 3,719 | 0.58 | 68 MB |
| `bin/sqlite-pe-O2.exe` | 2,188 | 292,786 | 0.4 | 68.2 | 607.8 | 680.8 | 219.7 / 1,192 / 565.2 / 284.5 / 904.4 | 2.5 | 3,600 | 0.48 | 67 MB |
| `bin/lua-gcc-O2` | 778 | 44,998 | 0.4 | 19.1 | 84.0 | 104.7 | 29.0 / 129.5 / 59.5 / 13.1 / 135.8 | 0.7 | 9,267 | 0.54 | 26 MB |
| `bin/lua-pe-O2.exe` | 1,338 | 103,009 | 0.3 | 44.3 | 148.0 | 194.3 | 68.9 / 324.1 / 160.2 / 21.0 / 246.0 | 1.3 | 9,042 | 0.70 | 38 MB |
| `bin/minigzip-gcc-O2` | 172 | 14,215 | 0.2 | 7.2 | 30.9 | 39.2 | 7.1 / 35.2 / 11.6 / 4.2 / 36.0 | 0.2 | 5,565 | 0.46 | 19 MB |
| `big/godot-win64.exe` | 138,419 | 19,388,138 | 37.3 | 2,510 | 16,249 | 18,920 | 8,220 / 35,938 / 19,372 / 4,920 / 26,735 | 316.7 | 8,519 | 1.19 | 744 MB |
| `big/node` | 104,144 | 10,045,038 | 72.4 | 2,165 | 13,116 | 15,471 | 5,577 / 26,879 / 14,830 / 3,744 / 26,422 | 268.5 | 7,940 | 0.77 | 596 MB |

Not understood (counts over all functions):

| Binary | Unlifted instructions | Top mnemonics | Unresolved indirect jumps | Unknown block ends | Unproven jump tables | C gotos | Labels | Internal errors |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 | - | 2 | 0 | 0 | 1 | 1 | 0 |
| `small/m-pe-O2.exe` | 1,897 | fld 446, fstp 406, fxch 241, fmul 198, fadd 124 | 0 | 0 | 0 | 861 | 435 | 0 |
| `small/cpp-gcc-O2` | 0 | - | 3 | 0 | 0 | 85 | 56 | 0 |
| `bin/sqlite-gcc-O2` | 0 | - | 55 | 0 | 0 | 9,957 | 4,565 | 0 |
| `bin/sqlite-clang-O2` | 0 | - | 84 | 0 | 0 | 9,601 | 4,456 | 0 |
| `bin/sqlite-pe-O2.exe` | 1,897 | fld 446, fstp 406, fxch 241, fmul 198, fadd 124 | 84 | 0 | 0 | 10,511 | 4,866 | 0 |
| `bin/lua-gcc-O2` | 23 | fld 8, fstp 7, fnstsw 4, fprem 4 | 8 | 0 | 5 | 1,791 | 668 | 0 |
| `bin/lua-pe-O2.exe` | 2,442 | fld 615, fstp 556, fxch 287, fmul 224, fadd 137 | 11 | 0 | 31 | 4,705 | 1,429 | 0 |
| `bin/minigzip-gcc-O2` | 0 | - | 2 | 0 | 0 | 556 | 272 | 0 |
| `big/godot-win64.exe` | 3,491 | fstp 704, fld 589, movq 462, paddw 262, fnstsw 240 | 6,054 | 1 | 339 | 427,063 | 207,814 | 0 |
| `big/node` | 105,689 | vpclmulqdq 18193, vpxorq 16796, vaesenc 15631, vbroadcastf64x2 6864, vpternlogq 6325 | 3,823 | 1 | 712 | 304,990 | 136,785 | 0 |
<!-- status:end -->

## Validity

`fast-decomp selfcheck` (IR verifier after lift, after SSA construction, after simplification and
after the analysis; V3 equivalence of the lifted and the optimized IR, the frame-aware equivalence
of the optimized and the analyzed IR, and the emitter's AST check, each on 4 random states;
region-tree verifier) on every x86-64 binary of `small/` and `bin/` passes with 0 verification
failures and 0 internal errors (the 17 binaries, 18,485 functions; `cargo test -p fd-pipeline
--test corpus` with `FD_CORPUS` checks the brief's list on every run). `selfcheck --sample 20000`
on `big/godot-win64.exe`: 20,000 functions (2.7 M machine instructions), all pass, 170 s on the
loaded machine (5.1 s before the stack and AST checks joined).

## Known problems

- **The C is the raw presentation.** Without interface facts every call prints its register
  snapshot (`f(/*rdi*/ a, /*rsi*/ b, ... /*xmm7*/ xmm7)`), functions take the argument registers
  they read and return `__regs_t` when several result registers are candidates; summaries are
  scheduled and delivered (`callee summaries: N seen, 0 missing`) but carry nothing yet.
- **Compiling the output** (`gcc -fsyntax-only -std=gnu17 -fwrapv -w`, each function alone with
  the prelude): `m-gcc-O2` 21 of 34 functions, the first 300 of `sqlite-gcc-O2` 192. The rest
  fail on missing declarations of callees and globals (expected: no declarations header yet), on
  calls that disagree with a prototype in scope (the function itself when it recurses, libc
  prototypes of `<string.h>`/`<math.h>` that the prelude includes, import thunks defined under a
  libc name), and on pointer constants where an integer is needed (`v = "select 1";`,
  `return /*rax*/ "3.54.1";`, `__regs(/*rax*/ "many")`: a printer issue of `fd-emit`).
- **Gotos.** godot: 427,048 C gotos for 1.5 M `if`s; most come from stack and call noise that
  analysis will remove, the rest from the causes listed in STRUCTURE.md section 5.
- **Unlifted instructions**: x87 and MMX in the mingw runtime and godot; AVX-512 in `node`
  (105,689, mostly crypto code: `vpclmulqdq`, `vpxorq`, `vaesenc`).
- **Unresolved indirect jumps**: tail calls through function pointers (godot 6,054, node 3,823);
  discovery does not prove them (DISCOVERY.md, "Known misses").
- Steady-state allocations of a worker: 0 per function on the fixture; on the corpus about one
  per 20 functions, almost all in `fd-discover`'s `Function::graph` (PIPELINE.md).
