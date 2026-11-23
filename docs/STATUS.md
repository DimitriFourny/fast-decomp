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
stage's pointer, float and structure types) under a comment header; then the second pass redoes
the texts of the functions whose demand (a `likely` result no caller uses, kinds the callers
show), virtual calls' arguments or class flow change them, beside the class-flow solve; the
structures of all functions are merged (`types.h`) beside the data index (`strings.tsv`,
`globals.h`, ...; with the class model, `classes.tsv` and `methods.tsv`).
"emit" below is the header plus `fd_emit::emit`. Machine: the shared 6-core development VM. The
tables below were regenerated on 2026-11-23 on the perf2 branch, the only agent running (load
average 1 to 3); against `main` before it, interleaved runs: Godot total 23.2–23.6 s → 19.7–19.9
s, node 15.1–15.4 → 12.5–12.8 s, OpenTTD 3.79–3.93 → 3.39–3.53 s, `sqlite-gcc-O2` 0.314–0.324 →
0.273–0.283 s (PERF.md section 7). The unlifted mnemonics now count each function once (they
counted the functions of the second pass twice), and Godot's structure counts are those of the
deterministic second pass (PERF.md section 7, "Determinism"). Regenerated again on 2026-11-23 on
the cells branch (the class flow's new cells, CLASSES.md section 18b; load 2 to 6, alone but
for the coordinator's last runs): Godot's virtual calls with the receiver's class 12,333 →
13,014, OpenTTD's 1,078 → 1,310; interleaved runs against `main`: Godot total 19.56–19.60 s →
19.86–20.13 s, process CPU of the function phase 98.8–99.0 → 101.7–101.8 s, `sqlite-gcc-O2`
0.279–0.282 → 0.275–0.276 s.

<!-- status:begin -->
Speed (`fast-decomp bench --json --jobs 6`, one run each; times in ms, wall unless noted):

| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / analyze / types / data / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 34 | 697 | 0.5 | 3.5 | 3.0 | 7.6 | 1.3 / 2.5 / 2.2 / 0.6 / 0.1 / 0.5 / 1.6 | 0.3 | 11,241 | 0.23 | 13 MB |
| `small/m-pe-O2.exe` | 561 | 41,053 | 0.7 | 13.4 | 42.8 | 58.4 | 18.3 / 58.3 / 64.7 / 15.2 / 1.9 / 17.3 / 64.6 | 3.3 | 13,109 | 0.96 | 32 MB |
| `small/cpp-gcc-O2` | 67 | 1,669 | 0.5 | 4.2 | 6.3 | 12.1 | 3.4 / 3.9 / 4.3 / 1.4 / 0.1 / 2.2 / 3.8 | 0.5 | 10,553 | 0.26 | 15 MB |
| `bin/sqlite-gcc-O2` | 1,646 | 214,508 | 0.7 | 18.0 | 271.3 | 300.3 | 85.3 / 345.4 / 330.7 / 130.9 / 14.6 / 194.8 / 327.4 | 18.8 | 6,068 | 0.79 | 87 MB |
| `bin/sqlite-clang-O2` | 1,640 | 254,272 | 1.3 | 17.6 | 320.2 | 350.0 | 92.4 / 373.6 / 361.5 / 146.5 / 16.7 / 205.1 / 361.1 | 16.6 | 5,122 | 0.79 | 86 MB |
| `bin/sqlite-pe-O2.exe` | 2,188 | 292,786 | 0.7 | 31.9 | 346.4 | 391.0 | 120.5 / 411.5 / 399.0 / 152.3 / 16.8 / 226.5 / 417.8 | 19.8 | 6,316 | 0.85 | 106 MB |
| `bin/lua-gcc-O2` | 778 | 44,998 | 1.3 | 14.3 | 83.4 | 102.0 | 30.8 / 66.3 / 78.3 / 38.0 / 3.5 / 46.8 / 82.3 | 12.5 | 9,329 | 0.54 | 36 MB |
| `bin/lua-pe-O2.exe` | 1,338 | 103,009 | 1.0 | 26.4 | 130.2 | 161.3 | 46.4 / 151.5 / 146.8 / 51.6 / 6.1 / 71.8 / 158.4 | 14.3 | 10,279 | 0.79 | 50 MB |
| `bin/minigzip-gcc-O2` | 172 | 14,215 | 0.5 | 5.0 | 21.6 | 28.3 | 8.2 / 20.9 / 23.2 / 7.8 / 1.0 / 11.1 / 21.6 | 1.5 | 7,971 | 0.66 | 23 MB |
| `big/godot-win64.exe` | 137,813 | 19,373,159 | 27.4 | 1,114 | 17,152 | 19,758 | 7,182 / 21,210 / 22,091 / 9,687 / 1,227 / 10,793 / 24,542 | 1,956 | 8,035 | 1.13 | 1,089 MB |
| `big/node` | 104,144 | 10,045,299 | 93.6 | 927.5 | 10,548 | 12,535 | 3,919 / 12,708 / 14,471 / 6,066 / 642.2 / 6,271 / 15,295 | 1,183 | 9,873 | 0.95 | 1,124 MB |
| `big/openttd-msvc.exe` | 112,712 | 2,724,539 | 23.8 | 309.2 | 2,797 | 3,320 | 1,209 / 3,258 / 4,141 / 1,587 / 183.0 / 1,181 / 3,873 | 656.7 | 40,303 | 0.97 | 366 MB |

Not understood (counts over all functions):

| Binary | Unlifted instructions | Top mnemonics | Unresolved indirect jumps | Unknown block ends | Unproven jump tables | C gotos | Labels | Internal errors |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 | - | 0 | 0 | 0 | 0 | 0 | 0 |
| `small/m-pe-O2.exe` | 1,897 | fld 446, fstp 406, fxch 241, fmul 198, fadd 124 | 0 | 0 | 0 | 210 | 119 | 0 |
| `small/cpp-gcc-O2` | 0 | - | 0 | 0 | 0 | 53 | 28 | 0 |
| `bin/sqlite-gcc-O2` | 0 | - | 0 | 0 | 0 | 4,119 | 1,891 | 0 |
| `bin/sqlite-clang-O2` | 0 | - | 0 | 0 | 0 | 3,541 | 1,671 | 0 |
| `bin/sqlite-pe-O2.exe` | 1,897 | fld 446, fstp 406, fxch 241, fmul 198, fadd 124 | 1 | 0 | 0 | 3,759 | 1,782 | 0 |
| `bin/lua-gcc-O2` | 23 | fld 8, fstp 7, fnstsw 4, fprem 4 | 0 | 0 | 5 | 930 | 246 | 0 |
| `bin/lua-pe-O2.exe` | 2,442 | fld 615, fstp 556, fxch 287, fmul 224, fadd 137 | 4 | 0 | 30 | 2,616 | 471 | 0 |
| `bin/minigzip-gcc-O2` | 0 | - | 0 | 0 | 0 | 283 | 117 | 0 |
| `big/godot-win64.exe` | 3,491 | fstp 704, fld 589, movq 462, paddw 262, fnstsw 240 | 33 | 0 | 199 | 167,923 | 73,061 | 0 |
| `big/node` | 105,689 | vpclmulqdq 18193, vpxorq 16832, vaesenc 15631, vbroadcastf64x2 6864, vpternlogq 6325 | 1,032 | 1 | 572 | 96,735 | 46,359 | 0 |
| `big/openttd-msvc.exe` | 19 | pcmpistri 5, vpermd 3, fld 2, fnclex 2, fstp 2 | 11 | 1 | 78 | 8,327 | 4,893 | 0 |

Interfaces (`fd-analysis` interface stage; IR sizes per machine instruction):

| Binary | IR optimized / analyzed | calldef / param share | Snapshot registers per call / per return | Calls: summary / prototype / unknown | Argument lists proven | Parameters proven / likely | Results void / value proven / likely / undecided | Variadic | Frame fully proven | Demand reruns |
| --- | --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 2.34 / 1.63 | 2.6 % / 5.1 % | 4.23 / 1.95 | 67.7 % / 25.8 % / 6.5 % | 35 | 34 / 0 | 10 / 0 / 22 / 2 | 0 | 33 | 6 |
| `small/m-pe-O2.exe` | 2.41 / 1.99 | 1.7 % / 4.0 % | 3.04 / 1.56 | 94.1 % / 4.6 % / 1.4 % | 1,225 | 560 / 1 | 90 / 0 / 465 / 6 | 4 | 554 | 52 |
| `small/cpp-gcc-O2` | 2.34 / 1.86 | 3.2 % / 17.3 % | 4.89 / 1.94 | 26.9 % / 49.5 % / 23.7 % | 99 | 67 / 0 | 34 / 0 / 22 / 11 | 0 | 62 | 16 |
| `bin/sqlite-gcc-O2` | 2.26 / 2.07 | 6.6 % / 15.4 % | 8.68 / 3.52 | 78.8 % / 5.9 % / 15.3 % | 9,082 | 1,604 / 42 | 492 / 0 / 1,153 / 1 | 19 | 1,645 | 300 |
| `bin/sqlite-clang-O2` | 2.29 / 2.11 | 6.2 % / 15.9 % | 9.44 / 3.50 | 67.2 % / 7.7 % / 25.0 % | 8,279 | 1,596 / 44 | 500 / 0 / 1,139 / 1 | 20 | 1,625 | 235 |
| `bin/sqlite-pe-O2.exe` | 2.16 / 1.87 | 3.2 % / 9.8 % | 5.87 / 1.76 | 74.7 % / 0.8 % / 24.5 % | 9,412 | 2,151 / 37 | 632 / 0 / 1,547 / 9 | 22 | 2,177 | 331 |
| `bin/lua-gcc-O2` | 2.14 / 1.83 | 7.9 % / 12.9 % | 5.89 / 3.35 | 81.2 % / 8.9 % / 9.8 % | 3,278 | 749 / 29 | 226 / 0 / 522 / 30 | 5 | 754 | 227 |
| `bin/lua-pe-O2.exe` | 2.25 / 1.85 | 3.1 % / 6.8 % | 5.28 / 1.66 | 84.4 % / 6.9 % / 8.6 % | 4,929 | 1,316 / 22 | 294 / 0 / 1,002 / 42 | 9 | 1,287 | 264 |
| `bin/minigzip-gcc-O2` | 2.18 / 1.94 | 2.1 % / 12.9 % | 5.19 / 2.55 | 57.5 % / 31.7 % / 10.7 % | 428 | 172 / 0 | 37 / 0 / 132 / 3 | 1 | 170 | 33 |
| `big/godot-win64.exe` | 1.69 / 1.44 | 3.3 % / 6.0 % | 4.20 / 1.59 | 91.9 % / 2.7 % / 5.4 % | 1,886,028 | 136,811 / 1,002 | 74,818 / 0 / 62,317 / 678 | 106 | 129,693 | 15,664 |
| `big/node` | 2.10 / 1.88 | 6.9 % / 11.0 % | 6.76 / 3.55 | 77.1 % / 13.0 % / 9.9 % | 584,078 | 101,399 / 2,745 | 29,431 / 0 / 70,904 / 3,809 | 89 | 79,431 | 21,758 |
| `big/openttd-msvc.exe` | 2.69 / 1.73 | 3.6 % / 5.2 % | 6.54 / 1.45 | 91.8 % / 0.9 % / 7.3 % | 179,757 | 112,258 / 454 | 34,080 / 0 / 77,755 / 877 | 10 | 104,906 | 5,618 |

Types (`fd-analysis` type stage and the whole-program structure merge, TYPES.md):

| Binary | Pointer / float / signed values | Conflicts | Structure views (adopted / library) | View fields | Tags → structures | Merged fields | Merges refused | Merge (ms) |
| --- | --- | ---: | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 86 / 19 / 33 | 1 | 5 (2 / 0) | 6 | 4 → 1 | 3 | 0 | 0.0 |
| `small/m-pe-O2.exe` | 1,530 / 2,016 / 810 | 229 | 174 (1 / 17) | 336 | 161 → 158 | 333 | 0 | 0.2 |
| `small/cpp-gcc-O2` | 418 / 17 / 88 | 1 | 41 (12 / 2) | 60 | 27 → 26 | 58 | 0 | 0.1 |
| `bin/sqlite-gcc-O2` | 60,292 / 238 / 8,820 | 42 | 9,169 (4,410 / 20) | 18,105 | 6,946 → 3,738 | 9,257 | 745 | 7.5 |
| `bin/sqlite-clang-O2` | 72,331 / 474 / 10,482 | 97 | 9,124 (4,287 / 20) | 20,686 | 7,217 → 3,695 | 9,888 | 921 | 7.8 |
| `bin/sqlite-pe-O2.exe` | 70,643 / 2,389 / 11,111 | 265 | 8,717 (3,931 / 33) | 20,914 | 7,112 → 3,598 | 9,833 | 741 | 8.2 |
| `bin/lua-gcc-O2` | 9,454 / 393 / 1,520 | 84 | 1,925 (1,038 / 107) | 2,798 | 1,249 → 453 | 1,297 | 423 | 1.5 |
| `bin/lua-pe-O2.exe` | 14,501 / 2,354 / 3,289 | 336 | 2,238 (1,013 / 118) | 3,730 | 1,610 → 752 | 1,880 | 260 | 1.8 |
| `bin/minigzip-gcc-O2` | 3,474 / 0 / 265 | 5 | 221 (92 / 20) | 985 | 184 → 78 | 508 | 22 | 0.3 |
| `big/godot-win64.exe` | 3,790,395 / 373,112 / 334,726 | 11,155 | 532,482 (223,549 / 10,479) | 966,080 | 293,810 → 237,631 | 660,565 | 24,197 | 411.5 |
| `big/node` | 2,875,525 / 29,854 / 215,527 | 10,939 | 327,487 (144,434 / 1,254) | 654,837 | 226,147 → 152,158 | 426,281 | 33,082 | 283.7 |
| `big/openttd-msvc.exe` | 657,636 / 2,763 / 41,396 | 1,004 | 98,216 (36,611 / 519) | 214,371 | 66,847 → 54,386 | 153,944 | 3,701 | 79.6 |

Data (`fd-data`: constant memory folded by the simplifier, the program's data index, DATA.md):

| Binary | Loads folded | Calls made direct | Strings referenced / scanned | Globals | Vtables (RTTI / installed) | Vtable entries | Xrefs | Index (ms) |
| --- | ---: | ---: | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 11 | 0 | 11 / 1 | 5 | 0 (0 / 0) | 0 | 56 | 0.5 |
| `small/m-pe-O2.exe` | 1,088 | 1 | 11 / 85 | 95 | 0 (0 / 0) | 0 | 689 | 1.5 |
| `small/cpp-gcc-O2` | 5 | 0 | 9 / 5 | 5 | 2 (2 / 2) | 8 | 125 | 0.9 |
| `bin/sqlite-gcc-O2` | 308 | 0 | 807 / 495 | 263 | 0 (0 / 0) | 0 | 9,257 | 4.7 |
| `bin/sqlite-clang-O2` | 591 | 0 | 907 / 489 | 292 | 0 (0 / 0) | 0 | 10,766 | 5.2 |
| `bin/sqlite-pe-O2.exe` | 1,442 | 1 | 949 / 715 | 578 | 0 (0 / 0) | 0 | 11,543 | 6.6 |
| `bin/lua-gcc-O2` | 242 | 0 | 434 / 128 | 92 | 0 (0 / 0) | 0 | 3,486 | 2.1 |
| `bin/lua-pe-O2.exe` | 1,276 | 1 | 491 / 356 | 205 | 0 (0 / 0) | 0 | 4,407 | 3.0 |
| `bin/minigzip-gcc-O2` | 17 | 0 | 51 / 7 | 28 | 0 (0 / 0) | 0 | 445 | 1.6 |
| `big/godot-win64.exe` | 331,671 | 6 | 131,186 / 55,772 | 45,985 | 9,669 (8,450 / 8,205) | 185,947 | 1,292,727 | 1,355 |
| `big/node` | 38,274 | 15 | 30,656 / 305,248 | 20,350 | 4,078 (407 / 3,878) | 32,002 | 541,261 | 961.6 |
| `big/openttd-msvc.exe` | 10,763 | 8 | 7,367 / 7,620 | 58,071 | 1,179 (1,158 / 1,175) | 13,127 | 245,693 | 140.8 |

Classes (`fd-classes`: the class model, built before the function phase, CLASSES.md):

| Binary | Classes (RTTI / only bases) | Vtables | Base edges rtti / likely | Slots: introduced / override / inherited / pure / destructor / deleting / thunk / unknown | Folded | Constructor / destructor candidates | Sizes | Functions named | Build (ms) |
| --- | --- | ---: | --- | --- | ---: | --- | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.0 |
| `small/m-pe-O2.exe` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `small/cpp-gcc-O2` | 3 (3 / 1) | 2 | 2 / 0 | 4 / 0 / 0 / 0 / 2 / 2 / 0 / 0 | 0 | 0 / 0 | 2 | 0 | 0.2 |
| `bin/sqlite-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/sqlite-clang-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/sqlite-pe-O2.exe` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/lua-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.1 |
| `bin/lua-pe-O2.exe` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.0 |
| `bin/minigzip-gcc-O2` | 0 (0 / 0) | 0 | 0 / 0 | 0 / 0 / 0 / 0 / 0 / 0 / 0 / 0 | 0 | 0 / 0 | 0 | 0 | 0.0 |
| `big/godot-win64.exe` | 8,745 (8,606 / 256) | 8,584 | 8,523 / 0 | 21,141 / 40,374 / 112,597 / 7,303 / 6,031 / 6,034 / 60 / 300 | 41,082 | 1,348 / 11,374 | 7,743 | 59,630 | 682.6 |
| `big/node` | 3,865 (403 / 6) | 4,069 | 431 / 2,230 | 13,743 / 4,886 / 7,448 / 1,768 / 3,493 / 3,487 / 651 / 94 | 12,923 | 2,244 / 2,243 | 1,481 | 0 | 362.4 |
| `big/openttd-msvc.exe` | 1,163 (1,163 / 31) | 1,158 | 1,101 / 0 | 1,635 / 2,800 / 8,004 / 0 / 0 / 736 / 29 / 0 | 255 | 2,142 / 380 | 1,103 | 7,208 | 64.6 |

Names from strings (`fd-names` strnames, NAMES.md sections 5 and 6, `likely`, built beside the class model):

| Binary | Reporters | Reporter calls | Functions with a source file | Named (had no name / had the class model's) | Candidates only | Registration tables / entries / named | Without a name after | Build (ms) |
| --- | ---: | ---: | ---: | --- | ---: | --- | ---: | ---: |
| `small/m-gcc-O2` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 0 | 0.0 |
| `small/m-pe-O2.exe` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 521 | 0.0 |
| `small/cpp-gcc-O2` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 1 | 0.0 |
| `bin/sqlite-gcc-O2` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 0 | 0.3 |
| `bin/sqlite-clang-O2` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 0 | 0.3 |
| `bin/sqlite-pe-O2.exe` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 2,090 | 0.3 |
| `bin/lua-gcc-O2` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 12 / 145 / 0 | 0 | 0.2 |
| `bin/lua-pe-O2.exe` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 11 / 135 / 107 | 1,119 | 0.2 |
| `bin/minigzip-gcc-O2` | 0 | 0 | 0 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 0 | 0.0 |
| `big/godot-win64.exe` | 19 | 75,108 | 34,201 | 8,482 (5,706 / 2,648) | 24,328 | 1 / 16 / 16 | 69,193 | 542.2 |
| `big/node` | 23 | 14,521 | 5,501 | 2,316 (0 / 0) | 1,237 | 1 / 675 / 0 | 60 | 356.3 |
| `big/openttd-msvc.exe` | 2 | 800 | 683 | 0 (0 / 0) | 0 | 0 / 0 / 0 | 105,092 | 21.9 |
<!-- status:end -->

**Names from strings** (NAMES.md sections 5 and 6, strnames branch, 2026-11-22, not yet in the
generated tables above; `scripts/status.py` now prints them): Godot 19 reporters, 75,108
reporter calls, 34,201 functions with a source file, 8,359 named by strings (5,711 had no name,
2,648 had the class model's `Class::vfN`), 1 registration table (16 names); `sub_<hex>` 75,131 →
69,404; 0.3–0.5 s beside the class model, C text +1.1 %. OpenTTD: 684 functions with a source
file. Lua (any build): 115 functions named by its `luaL_Reg` tables. Precision of the string
names against symbols: 92.6–97.4 % (unique), 92.4–100 % (unique-among).

## Validity

**Full selfcheck, cells branch** (2026-11-23, 4 seeds): `PASS all` in 835 s: every binary of
`small/` and `bin/`, Godot (137,813 functions, 166 s), node (88 s), OpenTTD (32 s), ninja
(1 s), zig (373 s), bun (148 s); 0 verify failures, 0 internal errors.

**Full selfcheck, perf2 branch** (2026-11-23, 4 seeds, while an export comparison ran beside
it): `PASS all` in 819 s: every binary of `small/` and `bin/`, Godot (137,813 functions,
183 s), node (88 s), OpenTTD (32 s), ninja (2 s), zig (380 s), bun (114 s); 0 verify failures,
0 internal errors.

**Full selfcheck** (`scripts/selfcheck_all.sh`, every function of every x86-64 corpus binary,
4 seeds, 2026-11-22, summary-sound branch): `PASS all` in 788 s: every binary of `small/` and
`bin/`, Godot (137,813 functions, 143 s), node (104,144, 87 s), OpenTTD (112,712, 32 s), zig
(188,846, 407 s) and bun (87,793, 97 s). bun's 137 `verify(summary)` failures are gone: the
summaries are now sound where a callee's summary is not available (INTERFACE.md section 2,
"Exits to code without a summary": tail calls inside a call-graph component are scheduled tail
callee first, tail cycles are a fixpoint, an unresolved jump's continuation may read every
register its snapshot lists, the callee-saved registers a tail call hands on unchanged are read
when the tail callee reads them), and the check now verifies at the function itself what its
exits hand on (section 6; applied to the earlier computation it finds 19,644 incomplete
summaries on bun, of which the old check saw 137 one call up). The earlier failures of Godot (4)
and node (4) and one of bun were fixed by the verify-fix branch: a condition tree higher than its
bound (STRUCTURE.md section 4, step 3) and an inlined call next to a load in a narrowed argument
(EMIT.md section 3).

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
