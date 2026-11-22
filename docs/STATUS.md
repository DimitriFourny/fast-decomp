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

| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / analyze / types / data / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 34 | 697 | 0.2 | 3.9 | 3.3 | 7.7 | 1.0 / 2.3 / 2.5 / 0.4 / 0.1 / 0.5 / 2.0 | 0.3 | 10,176 | 0.21 | 11 MB |
| `small/m-pe-O2.exe` | 561 | 41,053 | 0.1 | 12.9 | 42.4 | 57.0 | 19.9 / 58.0 / 74.8 / 14.8 / 2.1 / 12.4 / 52.8 | 2.2 | 13,222 | 0.97 | 28 MB |
| `small/cpp-gcc-O2` | 67 | 1,669 | 0.1 | 4.5 | 6.1 | 11.0 | 1.6 / 4.4 / 4.8 / 0.9 / 0.2 / 1.1 / 4.3 | 0.4 | 11,072 | 0.28 | 13 MB |
| `bin/sqlite-gcc-O2` | 1,646 | 214,508 | 0.8 | 18.8 | 267.4 | 291.7 | 89.1 / 378.0 / 369.1 / 99.4 / 17.6 / 67.2 / 332.5 | 10.8 | 6,155 | 0.80 | 82 MB |
| `bin/sqlite-clang-O2` | 1,640 | 254,272 | 0.6 | 17.9 | 297.4 | 321.2 | 92.6 / 406.3 / 400.9 / 105.3 / 18.8 / 71.2 / 347.7 | 11.2 | 5,514 | 0.85 | 82 MB |
| `bin/sqlite-pe-O2.exe` | 2,188 | 292,786 | 0.3 | 26.6 | 314.5 | 345.7 | 107.9 / 451.1 / 449.7 / 109.0 / 19.7 / 78.2 / 343.5 | 13.3 | 6,956 | 0.93 | 82 MB |
| `bin/lua-gcc-O2` | 778 | 44,998 | 0.3 | 13.5 | 66.8 | 82.2 | 20.3 / 73.4 / 80.7 / 17.8 / 3.8 / 14.0 / 78.1 | 4.7 | 11,649 | 0.67 | 30 MB |
| `bin/lua-pe-O2.exe` | 1,338 | 103,009 | 0.2 | 27.1 | 101.1 | 130.5 | 48.9 / 147.8 / 150.6 / 35.9 / 6.5 / 26.3 / 142.0 | 6.7 | 13,238 | 1.02 | 46 MB |
| `bin/minigzip-gcc-O2` | 172 | 14,215 | 0.2 | 5.1 | 26.5 | 32.9 | 8.1 / 23.3 / 31.7 / 5.4 / 1.1 / 4.4 / 20.1 | 6.9 | 6,497 | 0.54 | 21 MB |
| `big/godot-win64.exe` | 137,813 | 19,373,159 | 33.4 | 1,132 | 13,261 | 14,630 | 6,249 / 20,193 / 21,579 / 4,785 / 1,280 / 3,446 / 18,831 | 972.3 | 10,392 | 1.46 | 1,218 MB |
| `big/node` | 104,144 | 10,044,674 | 71.2 | 1,062 | 9,086 | 10,373 | 3,643 / 12,829 / 14,688 / 3,725 / 690.3 / 2,403 / 14,776 | 668.4 | 11,462 | 1.11 | 858 MB |

Not understood (counts over all functions):

| Binary | Unlifted instructions | Top mnemonics | Unresolved indirect jumps | Unknown block ends | Unproven jump tables | C gotos | Labels | Internal errors |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 | - | 0 | 0 | 0 | 0 | 0 | 0 |
| `small/m-pe-O2.exe` | 1,897 | fld 579, fstp 486, fmul 327, fxch 319, fadd 214 | 0 | 0 | 0 | 306 | 191 | 0 |
| `small/cpp-gcc-O2` | 0 | - | 0 | 0 | 0 | 62 | 43 | 0 |
| `bin/sqlite-gcc-O2` | 0 | - | 0 | 0 | 0 | 5,220 | 2,833 | 0 |
| `bin/sqlite-clang-O2` | 0 | - | 0 | 0 | 0 | 5,189 | 2,925 | 0 |
| `bin/sqlite-pe-O2.exe` | 1,897 | fld 579, fstp 486, fmul 327, fxch 319, fadd 214 | 1 | 0 | 0 | 5,486 | 3,064 | 0 |
| `bin/lua-gcc-O2` | 23 | fld 8, fstp 7, fnstsw 4, fprem 4 | 0 | 0 | 5 | 1,037 | 341 | 0 |
| `bin/lua-pe-O2.exe` | 2,442 | fld 764, fstp 651, fxch 365, fmul 353, fadd 227 | 4 | 0 | 31 | 3,008 | 768 | 0 |
| `bin/minigzip-gcc-O2` | 0 | - | 0 | 0 | 0 | 327 | 163 | 0 |
| `big/godot-win64.exe` | 3,491 | fstp 821, fld 682, movq 462, fnstsw 277, paddw 262 | 34 | 0 | 345 | 240,243 | 132,405 | 0 |
| `big/node` | 105,689 | vpclmulqdq 18193, vpxorq 16796, vaesenc 15631, vbroadcastf64x2 6864, vpternlogq 6325 | 1,040 | 1 | 712 | 136,891 | 77,351 | 0 |

Interfaces (`fd-analysis` interface stage; IR sizes per machine instruction):

| Binary | IR optimized / analyzed | calldef / param share | Snapshot registers per call / per return | Calls: summary / prototype / unknown | Argument lists proven | Parameters proven / likely | Results void / value proven / likely / undecided | Variadic | Frame fully proven | Demand reruns |
| --- | --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 2.34 / 1.63 | 2.6 % / 5.1 % | 4.23 / 1.95 | 67.7 % / 25.8 % / 6.5 % | 35 | 34 / 0 | 10 / 0 / 22 / 2 | 0 | 33 | 6 |
| `small/m-pe-O2.exe` | 2.41 / 1.99 | 1.7 % / 4.0 % | 3.04 / 1.56 | 94.1 % / 4.6 % / 1.4 % | 1,225 | 560 / 1 | 69 / 0 / 486 / 6 | 4 | 554 | 48 |
| `small/cpp-gcc-O2` | 2.34 / 1.86 | 3.2 % / 17.3 % | 4.89 / 1.94 | 26.9 % / 49.5 % / 23.7 % | 99 | 67 / 0 | 34 / 0 / 22 / 11 | 0 | 62 | 17 |
| `bin/sqlite-gcc-O2` | 2.26 / 2.07 | 6.6 % / 15.4 % | 8.68 / 3.52 | 78.8 % / 5.9 % / 15.3 % | 9,053 | 1,600 / 46 | 407 / 0 / 1,238 / 1 | 19 | 1,645 | 327 |
| `bin/sqlite-clang-O2` | 2.29 / 2.11 | 6.2 % / 15.9 % | 9.44 / 3.50 | 67.2 % / 7.7 % / 25.0 % | 8,264 | 1,591 / 49 | 305 / 0 / 1,334 / 1 | 20 | 1,625 | 252 |
| `bin/sqlite-pe-O2.exe` | 2.16 / 1.87 | 3.2 % / 9.8 % | 5.86 / 1.76 | 74.7 % / 0.8 % / 24.5 % | 9,398 | 2,150 / 38 | 467 / 0 / 1,712 / 9 | 22 | 2,177 | 398 |
| `bin/lua-gcc-O2` | 2.14 / 1.83 | 7.9 % / 12.9 % | 5.90 / 3.35 | 81.2 % / 8.9 % / 9.8 % | 3,264 | 747 / 31 | 222 / 0 / 526 / 30 | 5 | 754 | 202 |
| `bin/lua-pe-O2.exe` | 2.25 / 1.85 | 3.1 % / 6.8 % | 5.03 / 1.66 | 84.4 % / 6.9 % / 8.6 % | 4,918 | 1,315 / 23 | 266 / 0 / 1,029 / 43 | 9 | 1,285 | 237 |
| `bin/minigzip-gcc-O2` | 2.18 / 1.94 | 2.1 % / 12.9 % | 5.19 / 2.55 | 57.5 % / 31.7 % / 10.7 % | 428 | 172 / 0 | 37 / 0 / 132 / 3 | 1 | 170 | 30 |
| `big/godot-win64.exe` | 1.69 / 1.44 | 3.3 % / 6.0 % | 4.19 / 1.59 | 91.9 % / 2.7 % / 5.4 % | 1,885,926 | 136,965 / 848 | 35,547 / 0 / 101,471 / 795 | 106 | 129,593 | 13,848 |
| `big/node` | 2.09 / 1.88 | 6.9 % / 11.0 % | 6.63 / 3.59 | 77.1 % / 13.0 % / 9.9 % | 582,364 | 101,263 / 2,881 | 26,282 / 0 / 73,918 / 3,944 | 89 | 79,473 | 17,047 |

Types (`fd-analysis` type stage and the whole-program structure merge, TYPES.md):

| Binary | Pointer / float / signed values | Conflicts | Structure views (adopted / library) | View fields | Tags → structures | Merged fields | Merges refused | Merge (ms) |
| --- | --- | ---: | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 88 / 19 / 32 | 1 | 5 (2 / 0) | 6 | 4 → 1 | 3 | 0 | 0.1 |
| `small/m-pe-O2.exe` | 1,522 / 2,016 / 810 | 229 | 174 (1 / 17) | 336 | 161 → 158 | 333 | 0 | 0.1 |
| `small/cpp-gcc-O2` | 419 / 17 / 85 | 1 | 43 (10 / 2) | 64 | 33 → 32 | 63 | 0 | 0.0 |
| `bin/sqlite-gcc-O2` | 60,936 / 238 / 8,668 | 43 | 9,175 (4,364 / 20) | 18,082 | 6,969 → 3,836 | 9,520 | 795 | 8.0 |
| `bin/sqlite-clang-O2` | 74,055 / 480 / 10,684 | 131 | 9,253 (4,270 / 20) | 20,829 | 7,351 → 3,843 | 10,125 | 937 | 8.9 |
| `bin/sqlite-pe-O2.exe` | 71,560 / 2,392 / 11,210 | 272 | 8,866 (3,925 / 33) | 21,144 | 7,263 → 3,771 | 10,148 | 781 | 9.2 |
| `bin/lua-gcc-O2` | 9,427 / 393 / 1,530 | 80 | 1,919 (1,022 / 107) | 2,799 | 1,249 → 457 | 1,270 | 418 | 1.5 |
| `bin/lua-pe-O2.exe` | 13,929 / 2,354 / 3,272 | 334 | 2,224 (1,000 / 118) | 3,719 | 1,600 → 739 | 1,864 | 253 | 1.7 |
| `bin/minigzip-gcc-O2` | 3,569 / 0 / 265 | 5 | 221 (92 / 20) | 985 | 184 → 78 | 508 | 22 | 0.3 |
| `big/godot-win64.exe` | 3,795,544 / 373,119 / 335,738 | 10,924 | 556,069 (234,805 / 10,481) | 1,002,232 | 383,359 → 296,274 | 801,256 | 43,412 | 541.0 |
| `big/node` | 2,868,054 / 29,846 / 215,605 | 11,304 | 337,746 (145,277 / 1,254) | 671,208 | 249,983 → 168,896 | 461,318 | 36,021 | 383.2 |

Data (`fd-data`: constant memory folded by the simplifier, the program's data index, DATA.md):

| Binary | Loads folded | Calls made direct | Strings referenced / scanned | Globals | Vtables (RTTI / installed) | Vtable entries | Xrefs | Index (ms) |
| --- | ---: | ---: | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 11 | 0 | 11 / 1 | 5 | 0 (0 / 0) | 0 | 56 | 0.4 |
| `small/m-pe-O2.exe` | 1,088 | 1 | 11 / 85 | 95 | 0 (0 / 0) | 0 | 689 | 1.2 |
| `small/cpp-gcc-O2` | 5 | 0 | 9 / 5 | 5 | 2 (2 / 2) | 8 | 125 | 0.3 |
| `bin/sqlite-gcc-O2` | 308 | 0 | 807 / 495 | 263 | 0 (0 / 0) | 0 | 9,257 | 2.3 |
| `bin/sqlite-clang-O2` | 591 | 0 | 907 / 489 | 292 | 0 (0 / 0) | 0 | 10,766 | 2.8 |
| `bin/sqlite-pe-O2.exe` | 1,442 | 1 | 949 / 715 | 578 | 0 (0 / 0) | 0 | 11,543 | 2.8 |
| `bin/lua-gcc-O2` | 242 | 0 | 434 / 128 | 92 | 0 (0 / 0) | 0 | 3,486 | 1.2 |
| `bin/lua-pe-O2.exe` | 1,276 | 1 | 491 / 356 | 206 | 0 (0 / 0) | 0 | 4,408 | 1.7 |
| `bin/minigzip-gcc-O2` | 17 | 0 | 51 / 7 | 28 | 0 (0 / 0) | 0 | 445 | 0.7 |
| `big/godot-win64.exe` | 331,671 | 6 | 131,186 / 55,772 | 46,105 | 9,663 (8,251 / 8,177) | 185,814 | 1,292,861 | 370.7 |
| `big/node` | 38,241 | 15 | 30,659 / 305,245 | 20,357 | 4,610 (301 / 3,679) | 34,293 | 541,257 | 236.5 |
<!-- status:end -->

## Validity

`fast-decomp selfcheck` (IR verifier after lift, after SSA construction, after simplification and
after the analysis; V3 equivalence of the lifted and the optimized IR, the frame-aware equivalence
of the optimized and the analyzed IR, and the emitter's AST check, each on 4 random states;
region-tree verifier) on every x86-64 binary of `small/` and `bin/` passes with 0 verification
failures and 0 internal errors (the 17 binaries, 18,485 functions; `cargo test -p fd-pipeline
--test corpus` with `FD_CORPUS` checks the brief's list on every run). `selfcheck --sample 20000`
on `big/godot-win64.exe`: 20,000 functions (2.7 M machine instructions), all pass, 170 s on the
loaded machine (5.1 s before the stack and AST checks joined); every function of
`big/openttd-msvc.exe` (112,712) passes too.

## MSVC (`big/openttd-msvc.exe`, MSVC.md)

Not in the generated tables yet (add it to the `status.py` list). `fast-decomp bench --jobs 6`,
quiet machine: 112,712 functions, 2,724,539 machine instructions (19 unlifted: x87, `pcmpistri`,
`vpermd`, `rdsspq` in the C runtime), discover 366 ms, functions phase 2.30 s, peak RSS 332 MB;
11 unresolved indirect jumps, 1 unknown block end, 78 heuristic tables; 12,818 C gotos (0.11 per
function: godot 1.7, sqlite-pe 2.5; most OpenTTD functions are tiny dead leaf functions, MSVC.md);
calls 91.8 % summary, 0.9 % prototype, 7.3 % unknown; results 10,629 void, 101,206 likely, 877
undecided; frame fully proven 111,384 of 112,712 (98.8 %); 3,726 stack protectors removed; 6,386
`__clobbered_*` reads (upper bits of byte-written arguments). `selfcheck` on every function: 0
failures, 0 internal errors (326 s).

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
