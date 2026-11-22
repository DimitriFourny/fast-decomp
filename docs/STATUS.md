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

Pipeline today: load → discover → lift (with callee summaries and library prototypes) → SSA +
simplification with the image's read-only memory as constants (`optimize_with`, DATA.md) →
analysis (`fd-analysis`: stack frame, function interface, re-simplifications; types and
structures, TYPES.md; the summary is published here) → data scan (`fd-data`) → structuring →
**C text** (`fd-emit`, with the interface's parameters, call arguments and results and the type
stage's pointer, float and structure types) under a comment header; then return demand redoes
the texts of the functions whose `likely` result no caller uses, the structures of all functions
are merged (`types.h`) and the data index is built (`strings.tsv`, `globals.h`, ...).
"emit" below is the header plus `fd_emit::emit`. Machine: the shared 6-core development VM. The
tables below were regenerated on 2026-11-22 on a quiet machine (no other agent running, one
benchmark at a time).

<!-- status:begin -->
Speed (`fast-decomp bench --json --jobs 6`, one run each; times in ms, wall unless noted):

| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / analyze / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 34 | 697 | 0.2 | 3.2 | 2.8 | 6.3 | 0.8 / 1.6 / 2.2 / 1.6 / 1.5 | 0.2 | 12,128 | 0.25 | 10 MB |
| `small/m-pe-O2.exe` | 561 | 41,053 | 0.2 | 6.9 | 41.3 | 49.5 | 19.8 / 74.8 / 56.3 / 8.5 / 62.8 | 1.3 | 13,589 | 0.99 | 26 MB |
| `small/cpp-gcc-O2` | 67 | 1,669 | 0.1 | 3.2 | 5.8 | 9.4 | 1.3 / 3.7 / 5.5 / 0.8 / 4.0 | 0.4 | 11,644 | 0.29 | 12 MB |
| `bin/sqlite-gcc-O2` | 1,646 | 214,508 | 0.6 | 22.0 | 292.7 | 318.9 | 118.7 / 463.9 / 449.6 / 83.7 / 374.9 | 5.7 | 5,623 | 0.73 | 72 MB |
| `bin/sqlite-clang-O2` | 1,640 | 254,272 | 0.7 | 17.5 | 430.8 | 453.5 | 158.6 / 673.8 / 630.0 / 131.7 / 538.2 | 27.8 | 3,807 | 0.59 | 78 MB |
| `bin/sqlite-pe-O2.exe` | 2,188 | 292,786 | 0.4 | 41.7 | 586.9 | 632.6 | 224.9 / 941.3 / 880.6 / 169.9 / 719.7 | 37.0 | 3,728 | 0.50 | 77 MB |
| `bin/lua-gcc-O2` | 778 | 44,998 | 0.4 | 29.3 | 161.5 | 192.5 | 25.6 / 131.9 / 212.7 / 22.2 / 151.7 | 21.4 | 4,817 | 0.28 | 28 MB |
| `bin/lua-pe-O2.exe` | 1,338 | 103,009 | 0.3 | 40.8 | 175.0 | 218.1 | 90.4 / 281.2 / 302.4 / 47.1 / 226.3 | 18.5 | 7,644 | 0.59 | 40 MB |
| `bin/minigzip-gcc-O2` | 172 | 14,215 | 0.2 | 8.9 | 41.5 | 51.9 | 8.3 / 47.2 / 56.0 / 4.6 / 50.4 | 0.6 | 4,142 | 0.34 | 20 MB |
| `big/godot-win64.exe` | 137,813 | 19,373,159 | 42.8 | 1,863 | 23,321 | 25,335 | 12,435 / 40,051 / 45,311 / 7,005 / 30,026 | 1,134 | 5,909 | 0.83 | 913 MB |
| `big/node` | 104,144 | 10,044,674 | 67.2 | 938.8 | 12,603 | 13,688 | 5,664 / 20,481 / 23,476 / 3,842 / 19,870 | 578.4 | 8,264 | 0.80 | 674 MB |

Not understood (counts over all functions):

| Binary | Unlifted instructions | Top mnemonics | Unresolved indirect jumps | Unknown block ends | Unproven jump tables | C gotos | Labels | Internal errors |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 | - | 0 | 0 | 0 | 0 | 0 | 0 |
| `small/m-pe-O2.exe` | 1,897 | fld 579, fstp 486, fmul 327, fxch 319, fadd 214 | 0 | 0 | 0 | 318 | 198 | 0 |
| `small/cpp-gcc-O2` | 0 | - | 0 | 0 | 0 | 62 | 43 | 0 |
| `bin/sqlite-gcc-O2` | 0 | - | 0 | 0 | 0 | 5,222 | 2,834 | 0 |
| `bin/sqlite-clang-O2` | 0 | - | 0 | 0 | 0 | 5,191 | 2,926 | 0 |
| `bin/sqlite-pe-O2.exe` | 1,897 | fld 579, fstp 486, fmul 327, fxch 319, fadd 214 | 1 | 0 | 0 | 5,500 | 3,072 | 0 |
| `bin/lua-gcc-O2` | 23 | fld 8, fstp 7, fnstsw 4, fprem 4 | 0 | 0 | 5 | 1,037 | 341 | 0 |
| `bin/lua-pe-O2.exe` | 2,442 | fld 764, fstp 651, fxch 365, fmul 353, fadd 227 | 4 | 0 | 31 | 3,021 | 775 | 0 |
| `bin/minigzip-gcc-O2` | 0 | - | 0 | 0 | 0 | 327 | 163 | 0 |
| `big/godot-win64.exe` | 3,491 | fstp 822, fld 683, movq 462, fnstsw 277, paddw 262 | 34 | 0 | 345 | 240,477 | 132,526 | 0 |
| `big/node` | 105,689 | vpclmulqdq 18193, vpxorq 16796, vaesenc 15631, vbroadcastf64x2 6864, vpternlogq 6325 | 1,040 | 1 | 712 | 137,095 | 77,481 | 0 |

Interfaces (`fd-analysis` interface stage; IR sizes per machine instruction):

| Binary | IR optimized / analyzed | calldef / param share | Snapshot registers per call / per return | Calls: summary / prototype / unknown | Argument lists proven | Parameters proven / likely | Results void / value proven / likely / undecided | Variadic | Frame fully proven | Demand reruns |
| --- | --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 2.36 / 1.64 | 2.6 % / 5.1 % | 4.23 / 1.95 | 67.7 % / 25.8 % / 6.5 % | 35 | 34 / 0 | 10 / 0 / 22 / 2 | 0 | 33 | 6 |
| `small/m-pe-O2.exe` | 2.45 / 2.03 | 1.6 % / 4.0 % | 3.06 / 1.56 | 94.0 % / 4.6 % / 1.4 % | 1,227 | 560 / 1 | 71 / 0 / 484 / 6 | 4 | 554 | 50 |
| `small/cpp-gcc-O2` | 2.35 / 1.87 | 3.1 % / 17.3 % | 4.89 / 1.94 | 26.9 % / 49.5 % / 23.7 % | 99 | 67 / 0 | 35 / 0 / 21 / 11 | 0 | 62 | 18 |
| `bin/sqlite-gcc-O2` | 2.26 / 2.07 | 6.6 % / 15.3 % | 8.68 / 3.52 | 78.8 % / 5.9 % / 15.3 % | 9,053 | 1,600 / 46 | 406 / 0 / 1,239 / 1 | 19 | 1,645 | 326 |
| `bin/sqlite-clang-O2` | 2.30 / 2.11 | 6.2 % / 16.0 % | 9.44 / 3.50 | 67.2 % / 7.7 % / 25.0 % | 8,264 | 1,591 / 49 | 305 / 0 / 1,334 / 1 | 20 | 1,625 | 252 |
| `bin/sqlite-pe-O2.exe` | 2.17 / 1.88 | 3.2 % / 9.7 % | 5.87 / 1.76 | 74.7 % / 0.8 % / 24.5 % | 9,400 | 2,150 / 38 | 468 / 0 / 1,711 / 9 | 22 | 2,177 | 399 |
| `bin/lua-gcc-O2` | 2.15 / 1.84 | 7.9 % / 12.8 % | 5.90 / 3.35 | 81.2 % / 8.9 % / 9.8 % | 3,264 | 747 / 31 | 222 / 0 / 526 / 30 | 5 | 754 | 202 |
| `bin/lua-pe-O2.exe` | 2.27 / 1.87 | 3.0 % / 6.8 % | 5.03 / 1.66 | 84.4 % / 6.9 % / 8.6 % | 4,920 | 1,315 / 23 | 268 / 0 / 1,027 / 43 | 9 | 1,285 | 239 |
| `bin/minigzip-gcc-O2` | 2.19 / 1.95 | 2.1 % / 12.9 % | 5.19 / 2.55 | 57.5 % / 31.7 % / 10.7 % | 428 | 172 / 0 | 37 / 0 / 132 / 3 | 1 | 170 | 30 |
| `big/godot-win64.exe` | 1.72 / 1.47 | 3.3 % / 6.0 % | 4.21 / 1.60 | 91.6 % / 2.7 % / 5.7 % | 1,885,945 | 136,959 / 854 | 35,551 / 0 / 101,467 / 795 | 106 | 129,593 | 13,852 |
| `big/node` | 2.10 / 1.89 | 6.9 % / 11.0 % | 6.63 / 3.59 | 77.1 % / 13.0 % / 9.9 % | 582,374 | 101,263 / 2,881 | 26,291 / 0 / 73,910 / 3,943 | 89 | 79,474 | 17,056 |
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
