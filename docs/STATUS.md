# Status

The project dashboard: what the whole pipeline does on the corpus today. The tables are
generated; regenerate them after every merge with

```sh
python3 scripts/status.py --write docs/STATUS.md \
    $FD_CORPUS/small/m-gcc-O2 $FD_CORPUS/small/m-pe-O2.exe $FD_CORPUS/small/cpp-gcc-O2 \
    $FD_CORPUS/bin/sqlite-gcc-O2 $FD_CORPUS/bin/sqlite-clang-O2 $FD_CORPUS/bin/sqlite-pe-O2.exe \
    $FD_CORPUS/bin/lua-gcc-O2 $FD_CORPUS/bin/lua-pe-O2.exe $FD_CORPUS/bin/minigzip-gcc-O2 \
    $FD_CORPUS/big/godot-win64.exe $FD_CORPUS/big/node $FD_CORPUS/big/openttd-msvc.exe
```

(files under `big/` run through `tools/heavy -m 6G`). Everything outside the markers is written by
hand.

After every merge, also run the routine validity check, `scripts/selfcheck_all.sh` (the full
`selfcheck` of every x86-64 binary of `small/`, `bin/` and `big/`, one `PASS`/`FAIL` line per
binary with the failing functions, exit status 1 on any failure; about 20 minutes, `--quick`
samples zig and bun: PIPELINE.md, "The routine check"). Its result goes in "Validity" below.

Pipeline today: load → discover → the class model (`fd-classes`, CLASSES.md: classes, hierarchy,
virtual slots and their owners, constructor and destructor candidates, names for the functions
only vtables know; built once before the function phase) → lift (with callee summaries and library prototypes) → SSA +
simplification with the image's read-only memory as constants (`optimize_with`, DATA.md) →
analysis (`fd-analysis`: stack frame, function interface, re-simplifications; types and
structures, TYPES.md; the summary is published here) → data scan (`fd-data`) → structuring →
**C text** (`fd-emit`, with the interface's parameters, call arguments and results and the type
stage's pointer, float and structure types) under a comment header; then return demand redoes
the texts of the functions whose `likely` result no caller uses, the structures of all functions
are merged (`types.h`) and the data index is built (`strings.tsv`, `globals.h`, ...; with the
class model, `classes.tsv` and `methods.tsv`).
"emit" below is the header plus `fd_emit::emit`. Machine: the shared 6-core development VM. The
tables below were regenerated on 2026-11-22 on the classes branch (load average 0.5 to 1.5); the
function headers gained the class model's lines (Godot's C text +11.6 MB) and "Total" its build
(Godot 0.56 s, node 0.38 s, OpenTTD 55 ms). The previous tables were measured under load (load
average 4 to 7: times about 1.5 times the quiet machine's).

<!-- status:begin -->
Speed (`fast-decomp bench --json --jobs 6`, one run each; times in ms, wall unless noted):

| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / analyze / types / data / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 34 | 697 | 0.2 | 4.6 | 3.0 | 8.4 | 0.9 / 3.0 / 2.2 / 0.4 / 0.1 / 0.5 / 1.6 | 0.2 | 11,509 | 0.24 | 12 MB |
| `small/m-pe-O2.exe` | 561 | 41,053 | 0.2 | 15.0 | 45.0 | 61.5 | 21.5 / 67.3 / 67.6 / 12.9 / 2.4 / 18.2 / 67.6 | 3.1 | 12,454 | 0.91 | 31 MB |
| `small/cpp-gcc-O2` | 67 | 1,669 | 0.1 | 4.4 | 6.0 | 11.5 | 1.5 / 5.7 / 4.9 / 1.0 / 0.2 / 2.2 / 3.7 | 0.5 | 11,077 | 0.28 | 14 MB |
| `bin/sqlite-gcc-O2` | 1,646 | 214,508 | 0.8 | 21.2 | 274.0 | 307.2 | 84.1 / 362.2 / 350.1 / 91.0 / 16.9 / 195.2 / 339.1 | 13.8 | 6,007 | 0.78 | 82 MB |
| `bin/sqlite-clang-O2` | 1,640 | 254,272 | 0.8 | 17.1 | 366.1 | 396.6 | 110.9 / 451.0 / 430.5 / 115.4 / 20.4 / 239.9 / 425.6 | 12.9 | 4,479 | 0.69 | 84 MB |
| `bin/sqlite-pe-O2.exe` | 2,188 | 292,786 | 0.5 | 31.4 | 383.1 | 428.1 | 113.2 / 455.5 / 432.0 / 115.7 / 19.6 / 237.7 / 423.4 | 14.7 | 5,711 | 0.76 | 97 MB |
| `bin/lua-gcc-O2` | 778 | 44,998 | 0.4 | 15.3 | 81.5 | 100.4 | 27.6 / 91.1 / 103.7 / 23.9 / 4.8 / 53.1 / 97.4 | 5.8 | 9,540 | 0.55 | 34 MB |
| `bin/lua-pe-O2.exe` | 1,338 | 103,009 | 0.3 | 28.6 | 128.6 | 161.3 | 50.1 / 174.2 / 175.4 / 41.3 / 7.7 / 85.1 / 176.5 | 9.4 | 10,403 | 0.80 | 48 MB |
| `bin/minigzip-gcc-O2` | 172 | 14,215 | 0.2 | 5.0 | 22.5 | 28.5 | 7.3 / 24.9 / 26.0 / 6.1 / 1.2 / 10.9 / 22.2 | 1.2 | 7,639 | 0.63 | 23 MB |
| `big/godot-win64.exe` | 137,813 | 19,373,159 | 27.2 | 1,084 | 15,896 | 18,545 | 6,479 / 21,622 / 22,691 / 5,225 / 1,310 / 9,987 / 23,373 | 1,002 | 8,670 | 1.22 | 1,018 MB |
| `big/node` | 104,144 | 10,045,299 | 87.2 | 920.3 | 10,431 | 12,563 | 3,890 / 14,016 / 15,903 / 4,066 / 736.9 / 6,230 / 15,778 | 764.8 | 9,984 | 0.96 | 1,010 MB |
| `big/openttd-msvc.exe` | 112,712 | 2,724,539 | 27.7 | 327.4 | 2,616 | 3,205 | 1,123 / 3,397 / 4,327 / 999.4 / 203.2 / 1,041 / 3,788 | 408.7 | 43,081 | 1.04 | 337 MB |

Not understood (counts over all functions):

| Binary | Unlifted instructions | Top mnemonics | Unresolved indirect jumps | Unknown block ends | Unproven jump tables | C gotos | Labels | Internal errors |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 | - | 0 | 0 | 0 | 0 | 0 | 0 |
| `small/m-pe-O2.exe` | 1,897 | fld 579, fstp 486, fmul 327, fxch 319, fadd 214 | 0 | 0 | 0 | 210 | 119 | 0 |
| `small/cpp-gcc-O2` | 0 | - | 0 | 0 | 0 | 53 | 28 | 0 |
| `bin/sqlite-gcc-O2` | 0 | - | 0 | 0 | 0 | 4,119 | 1,891 | 0 |
| `bin/sqlite-clang-O2` | 0 | - | 0 | 0 | 0 | 3,541 | 1,671 | 0 |
| `bin/sqlite-pe-O2.exe` | 1,897 | fld 579, fstp 486, fmul 327, fxch 319, fadd 214 | 1 | 0 | 0 | 3,759 | 1,782 | 0 |
| `bin/lua-gcc-O2` | 23 | fld 8, fstp 7, fnstsw 4, fprem 4 | 0 | 0 | 5 | 930 | 246 | 0 |
| `bin/lua-pe-O2.exe` | 2,442 | fld 783, fstp 670, fxch 365, fmul 353, fadd 227 | 4 | 0 | 30 | 2,616 | 471 | 0 |
| `bin/minigzip-gcc-O2` | 0 | - | 0 | 0 | 0 | 283 | 117 | 0 |
| `big/godot-win64.exe` | 3,491 | fstp 813, fld 682, movq 492, fnstsw 267, paddw 262 | 33 | 0 | 199 | 167,928 | 73,063 | 0 |
| `big/node` | 105,689 | vpclmulqdq 35982, vpxorq 33012, vaesenc 30712, vbroadcastf64x2 13728, vpternlogq 12493 | 1,032 | 1 | 572 | 96,618 | 46,296 | 0 |
| `big/openttd-msvc.exe` | 19 | pcmpistri 10, vpermd 3, fld 2, fnclex 2, fstp 2 | 11 | 1 | 78 | 8,316 | 4,891 | 0 |

Interfaces (`fd-analysis` interface stage; IR sizes per machine instruction):

| Binary | IR optimized / analyzed | calldef / param share | Snapshot registers per call / per return | Calls: summary / prototype / unknown | Argument lists proven | Parameters proven / likely | Results void / value proven / likely / undecided | Variadic | Frame fully proven | Demand reruns |
| --- | --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 2.34 / 1.63 | 2.6 % / 5.1 % | 4.23 / 1.95 | 67.7 % / 25.8 % / 6.5 % | 35 | 34 / 0 | 10 / 0 / 22 / 2 | 0 | 33 | 6 |
| `small/m-pe-O2.exe` | 2.41 / 1.99 | 1.7 % / 4.0 % | 3.04 / 1.56 | 94.1 % / 4.6 % / 1.4 % | 1,225 | 560 / 1 | 90 / 0 / 465 / 6 | 4 | 554 | 52 |
| `small/cpp-gcc-O2` | 2.34 / 1.86 | 3.2 % / 17.3 % | 4.89 / 1.94 | 26.9 % / 49.5 % / 23.7 % | 99 | 67 / 0 | 34 / 0 / 22 / 11 | 0 | 62 | 16 |
| `bin/sqlite-gcc-O2` | 2.26 / 2.07 | 6.6 % / 15.4 % | 8.68 / 3.52 | 78.8 % / 5.9 % / 15.3 % | 9,053 | 1,602 / 44 | 492 / 0 / 1,153 / 1 | 19 | 1,645 | 301 |
| `bin/sqlite-clang-O2` | 2.29 / 2.11 | 6.2 % / 15.9 % | 9.44 / 3.50 | 67.2 % / 7.7 % / 25.0 % | 8,266 | 1,596 / 44 | 499 / 0 / 1,140 / 1 | 20 | 1,625 | 236 |
| `bin/sqlite-pe-O2.exe` | 2.16 / 1.87 | 3.2 % / 9.8 % | 5.86 / 1.76 | 74.7 % / 0.8 % / 24.5 % | 9,398 | 2,150 / 38 | 632 / 0 / 1,547 / 9 | 22 | 2,177 | 331 |
| `bin/lua-gcc-O2` | 2.14 / 1.83 | 7.9 % / 12.9 % | 5.90 / 3.35 | 81.2 % / 8.9 % / 9.8 % | 3,264 | 747 / 31 | 226 / 0 / 522 / 30 | 5 | 754 | 228 |
| `bin/lua-pe-O2.exe` | 2.25 / 1.85 | 3.1 % / 6.8 % | 5.03 / 1.66 | 84.4 % / 6.9 % / 8.6 % | 4,918 | 1,315 / 23 | 294 / 0 / 1,002 / 42 | 9 | 1,287 | 265 |
| `bin/minigzip-gcc-O2` | 2.18 / 1.94 | 2.1 % / 12.9 % | 5.19 / 2.55 | 57.5 % / 31.7 % / 10.7 % | 428 | 172 / 0 | 37 / 0 / 132 / 3 | 1 | 170 | 33 |
| `big/godot-win64.exe` | 1.69 / 1.44 | 3.3 % / 6.0 % | 4.19 / 1.59 | 91.9 % / 2.7 % / 5.4 % | 1,885,918 | 136,807 / 1,006 | 74,649 / 0 / 62,486 / 678 | 106 | 129,693 | 11,570 |
| `big/node` | 2.09 / 1.87 | 6.8 % / 11.0 % | 6.58 / 3.50 | 77.1 % / 13.0 % / 9.9 % | 582,352 | 101,306 / 2,838 | 29,437 / 0 / 70,899 / 3,808 | 90 | 82,953 | 20,225 |
| `big/openttd-msvc.exe` | 2.68 / 1.68 | 3.3 % / 4.9 % | 4.83 / 1.37 | 91.8 % / 0.9 % / 7.3 % | 179,670 | 112,222 / 490 | 34,075 / 0 / 77,760 / 877 | 10 | 111,384 | 4,908 |

Types (`fd-analysis` type stage and the whole-program structure merge, TYPES.md):

| Binary | Pointer / float / signed values | Conflicts | Structure views (adopted / library) | View fields | Tags → structures | Merged fields | Merges refused | Merge (ms) |
| --- | --- | ---: | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 86 / 19 / 33 | 1 | 5 (2 / 0) | 6 | 4 → 1 | 3 | 0 | 0.0 |
| `small/m-pe-O2.exe` | 1,530 / 2,016 / 810 | 229 | 174 (1 / 17) | 336 | 161 → 158 | 333 | 0 | 0.1 |
| `small/cpp-gcc-O2` | 418 / 17 / 88 | 1 | 41 (12 / 2) | 60 | 27 → 26 | 58 | 0 | 0.0 |
| `bin/sqlite-gcc-O2` | 60,277 / 238 / 8,818 | 43 | 9,153 (4,380 / 20) | 18,099 | 6,942 → 3,746 | 9,283 | 744 | 7.4 |
| `bin/sqlite-clang-O2` | 72,317 / 474 / 10,479 | 96 | 9,115 (4,270 / 20) | 20,685 | 7,216 → 3,697 | 9,895 | 919 | 9.2 |
| `bin/sqlite-pe-O2.exe` | 70,637 / 2,389 / 11,108 | 265 | 8,713 (3,921 / 33) | 20,913 | 7,111 → 3,601 | 9,839 | 740 | 9.1 |
| `bin/lua-gcc-O2` | 9,436 / 393 / 1,520 | 84 | 1,919 (1,022 / 107) | 2,798 | 1,249 → 459 | 1,307 | 415 | 1.3 |
| `bin/lua-pe-O2.exe` | 14,490 / 2,354 / 3,288 | 336 | 2,232 (1,000 / 118) | 3,730 | 1,610 → 758 | 1,894 | 258 | 1.6 |
| `bin/minigzip-gcc-O2` | 3,474 / 0 / 265 | 5 | 221 (92 / 20) | 985 | 184 → 78 | 508 | 22 | 0.3 |
| `big/godot-win64.exe` | 3,789,156 / 373,118 / 334,730 | 11,150 | 526,596 (228,268 / 10,479) | 961,678 | 295,904 → 239,269 | 649,787 | 23,171 | 536.2 |
| `big/node` | 2,834,718 / 29,854 / 215,548 | 10,916 | 325,912 (145,070 / 1,250) | 653,315 | 225,736 → 151,606 | 423,979 | 32,482 | 359.7 |
| `big/openttd-msvc.exe` | 656,887 / 2,758 / 41,394 | 1,002 | 97,862 (35,957 / 519) | 214,085 | 67,768 → 55,347 | 154,704 | 3,701 | 92.4 |

Data (`fd-data`: constant memory folded by the simplifier, the program's data index, DATA.md):

| Binary | Loads folded | Calls made direct | Strings referenced / scanned | Globals | Vtables (RTTI / installed) | Vtable entries | Xrefs | Index (ms) |
| --- | ---: | ---: | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 11 | 0 | 11 / 1 | 5 | 0 (0 / 0) | 0 | 56 | 0.5 |
| `small/m-pe-O2.exe` | 1,088 | 1 | 11 / 85 | 95 | 0 (0 / 0) | 0 | 689 | 1.2 |
| `small/cpp-gcc-O2` | 5 | 0 | 9 / 5 | 5 | 2 (2 / 2) | 8 | 125 | 0.9 |
| `bin/sqlite-gcc-O2` | 308 | 0 | 807 / 495 | 263 | 0 (0 / 0) | 0 | 9,257 | 3.0 |
| `bin/sqlite-clang-O2` | 591 | 0 | 907 / 489 | 292 | 0 (0 / 0) | 0 | 10,766 | 2.8 |
| `bin/sqlite-pe-O2.exe` | 1,442 | 1 | 949 / 715 | 578 | 0 (0 / 0) | 0 | 11,543 | 3.3 |
| `bin/lua-gcc-O2` | 242 | 0 | 434 / 128 | 92 | 0 (0 / 0) | 0 | 3,486 | 1.9 |
| `bin/lua-pe-O2.exe` | 1,276 | 1 | 491 / 356 | 205 | 0 (0 / 0) | 0 | 4,407 | 2.0 |
| `bin/minigzip-gcc-O2` | 17 | 0 | 51 / 7 | 28 | 0 (0 / 0) | 0 | 445 | 0.6 |
| `big/godot-win64.exe` | 331,671 | 6 | 131,186 / 55,772 | 45,974 | 9,668 (8,450 / 8,204) | 185,947 | 1,292,714 | 981.5 |
| `big/node` | 38,241 | 15 | 30,656 / 305,248 | 20,349 | 4,610 (407 / 3,829) | 34,673 | 541,248 | 812.9 |
| `big/openttd-msvc.exe` | 10,763 | 8 | 7,365 / 7,622 | 58,065 | 1,172 (1,158 / 1,168) | 13,127 | 245,608 | 100.2 |

Classes (`fd-classes`: the class model, built before the function phase, CLASSES.md):

| Binary | Classes (RTTI / only bases) | Vtables | Base edges rtti / likely | Slots: introduced / override / inherited / pure / destructor / deleting / thunk / unknown | Folded | Constructor / destructor candidates | Sizes | Functions named | Build (ms) |
| --- | --- | ---: | --- | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.2 |
| `small/m-pe-O2.exe` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.0 |
| `small/cpp-gcc-O2` | 3 (3 / 1) | 2 | 2 / 0 | 4 / 0 / 0 / 0 / 2 / 2 / 0 / 0 | 0 | 0 / 0 | 2 | 0 | 0.5 |
| `bin/sqlite-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/sqlite-clang-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/sqlite-pe-O2.exe` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/lua-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/lua-pe-O2.exe` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.0 |
| `bin/minigzip-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.0 |
| `big/godot-win64.exe` | 8,743 (8,606 / 256) | 8,582 | 8,523 / 0 | 21,839 / 40,422 / 112,597 / 7,303 / 5,656 / 5,659 / 60 / 300 | 41,082 | 1,149 / 9,025 | 7,744 | 62,062 | 490.6 |
| `big/node` | 4,300 (403 / 6) | 4,459 | 431 / 2,005 | 16,577 / 4,608 / 6,982 / 2,278 / 3,493 / 3,486 / 562 / 160 | 14,305 | 2,230 / 2,254 | 1,508 | 0 | 389.8 |
| `big/openttd-msvc.exe` | 1,163 (1,163 / 31) | 1,158 | 1,101 / 0 | 1,635 / 2,800 / 8,004 / 0 / 0 / 736 / 29 / 0 | 255 | 2,142 / 380 | 1,103 | 7,208 | 48.9 |
<!-- status:end -->

## Validity

**Full selfcheck** (`scripts/selfcheck_all.sh`, every function of every x86-64 corpus binary,
2026-11-22, verify-fix branch): every binary of `small/` and `bin/` passes, and so do all of
Godot (137,813 functions), node (104,144), OpenTTD (112,712) and zig (188,846), with 4 seeds and
again with 8 (zig sampled at 8). bun: 137 of 87,793 functions fail `verify(summary)` (`<op> reads
entry <reg> but the summary does not`), not fixed: fragments of one machine function that
discovery made separate functions (`SharedTail`, `GapScan`) pass values to each other in any
register, and the interface stage models a tail call to a callee whose summary is not known yet
(same call-graph component) and the continuation of an unresolved jump (an unrecovered jump
table, a graph mismatch) as ABI-conformant (premise P1: they read only the argument registers).
The summaries of such fragments miss registers their continuations read; the check sees it one
step up, where a value reaches a register slot the callee's summary says it neither reads nor
preserves. The texts of these functions omit that data flow (e.g. `mov rbx, rdi; jmp frag`
prints without `a1`). The fix belongs to discovery (merging the fragments into their function)
or to the summaries of a component (a fixpoint, or no P1 for in-component jumps); see the
verify-fix report. The earlier failures of Godot (4) and node (4) and one of bun are fixed: a
condition tree higher than its bound (STRUCTURE.md section 4, step 3) and an inlined call next
to a load in a narrowed argument (EMIT.md section 3).

Older measurements:

`fast-decomp selfcheck` (IR verifier after lift, after SSA construction, after simplification and
after the analysis; V3 equivalence of the lifted and the optimized IR, the frame-aware equivalence
of the optimized and the analyzed IR, and the emitter's AST check, each on 4 random states;
region-tree verifier) on every x86-64 binary of `small/` and `bin/` passes with 0 verification
failures and 0 internal errors (the 17 binaries; `cargo test -p fd-pipeline --test corpus` with
`FD_CORPUS` checks the brief's list on every run). `selfcheck --sample 20000`: on
`big/godot-win64.exe` 20,000 functions (2.75 M machine instructions) all pass in 19.7 s (147–161 s
before the interpreter memory and the AST check's cut, PERF.md), on `big/openttd-msvc.exe` 20,000
functions all pass in 4.4 s (42–66 s before); the 17 binaries of `small/` and `bin/` take 0.04 to
3.3 s each. (Measured on the classes branch.)

## MSVC (`big/openttd-msvc.exe`, MSVC.md)

In the generated tables since the readability work. Before it, `fast-decomp bench --jobs 6`,
quiet machine: 112,712 functions, 2,724,539 machine instructions (19 unlifted: x87, `pcmpistri`,
`vpermd`, `rdsspq` in the C runtime), discover 366 ms, functions phase 2.30 s, peak RSS 332 MB;
11 unresolved indirect jumps, 1 unknown block end, 78 heuristic tables; 12,818 C gotos (0.11 per
function: godot 1.7, sqlite-pe 2.5; most OpenTTD functions are tiny dead leaf functions, MSVC.md);
calls 91.8 % summary, 0.9 % prototype, 7.3 % unknown; results 10,629 void, 101,206 likely, 877
undecided; frame fully proven 111,384 of 112,712 (98.8 %); 3,726 stack protectors removed; 6,386
`__clobbered_*` reads (upper bits of byte-written arguments; 1,928 since the arguments print at
the width the callee reads, EMIT.md "Narrow values"). `selfcheck` on every function: 0
failures, 0 internal errors (326 s).

## Readability (scripts/noise.py)

`python3 scripts/noise.py EXPORT...` counts the noise patterns of exports (single-file or
directory): `__clobbered_` reads, masks merged into narrow values, `/* likely */` marks, casts,
raw memory accesses, field addresses, signatures that disagree with their returns, structure
declarations. EMIT.md section 8 has the table before and after the readability work.

## Known problems

- **Compiling the output** (`gcc -fsyntax-only -std=gnu17 -fwrapv`, each function alone after
  the export's declarations): 235 of the first 300 `sqlite-gcc-O2` functions; the rest need
  declarations of globals and callees and prototypes that match.
- **Void functions with a value**: callbacks and API functions whose callers are not all known
  keep the scratch value their last statement leaves in `rax` as a `likely` result
  (INTERFACE.md section 7: 26 % of the source's void functions on `sqlite-gcc-O2`).
- **Indexed addresses** print with their casts (`(uint64_t)v7 + (uint64_t)((int64_t)(int32_t)(v8 -
  1) * 24)`): no array recognition yet.
- **Gotos.** Structuring causes in STRUCTURE.md section 5; the CFG rewrites in front of
  structuring (OPT.md section 5) remove 21 to 33 % of them on the optimised builds. (The tables
  above predate them.)
- **Unlifted instructions**: x87 and MMX in the mingw runtime and godot; AVX-512 in `node`.
- **Unresolved indirect jumps**: tail calls through function pointers; discovery does not prove
  them (DISCOVERY.md, "Known misses").
