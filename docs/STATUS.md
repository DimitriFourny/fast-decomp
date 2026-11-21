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

Pipeline today: load → discover → lift → SSA + simplification → structuring → **optimized IR
text** under a C comment header (`fd-emit` and `fd-analysis` are not integrated yet). "emit"
below is the time to print that IR text. Machine: the shared 6-core development VM; other agents
were building during the measurements, so times are upper bounds.

<!-- status:begin -->
Speed (`fast-decomp bench --json --jobs 6`, one run each; times in ms, wall unless noted):

| Binary | Functions | Instructions | Load | Discover | Functions phase | Total | lift / optimize / structure / emit (thread ms) | Driver (thread ms) | Functions/s | M insns/s | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 34 | 697 | 0.1 | 1.5 | 1.5 | 3.3 | 0.6 / 1.4 / 0.3 / 0.9 | 0.0 | 22,556 | 0.46 | 8 MB |
| `small/m-pe-O2.exe` | 561 | 41,053 | 0.1 | 3.7 | 23.6 | 28.0 | 20.3 / 50.6 / 5.9 / 45.3 | 0.4 | 23,803 | 1.74 | 16 MB |
| `small/cpp-gcc-O2` | 67 | 1,669 | 0.2 | 2.2 | 3.1 | 5.7 | 0.9 / 4.3 / 1.2 / 2.0 | 0.0 | 21,591 | 0.54 | 9 MB |
| `bin/sqlite-gcc-O2` | 1,646 | 214,508 | 0.7 | 16.0 | 133.6 | 153.3 | 62.6 / 353.7 / 73.5 / 245.5 | 1.5 | 12,320 | 1.61 | 49 MB |
| `bin/sqlite-clang-O2` | 1,640 | 254,272 | 1.0 | 19.9 | 182.9 | 207.4 | 88.2 / 419.6 / 61.2 / 314.2 | 1.9 | 8,968 | 1.39 | 49 MB |
| `bin/sqlite-pe-O2.exe` | 2,188 | 292,786 | 0.3 | 18.6 | 152.1 | 173.7 | 84.4 / 372.6 / 62.9 / 286.9 | 1.9 | 14,389 | 1.93 | 49 MB |
| `bin/lua-gcc-O2` | 778 | 44,998 | 0.3 | 12.0 | 35.6 | 48.7 | 17.9 / 60.4 / 11.4 / 61.4 | 0.7 | 21,826 | 1.26 | 17 MB |
| `bin/lua-pe-O2.exe` | 1,338 | 103,009 | 0.2 | 24.3 | 66.5 | 93.1 | 34.7 / 164.4 / 23.7 / 129.9 | 1.3 | 20,110 | 1.55 | 24 MB |
| `bin/minigzip-gcc-O2` | 172 | 14,215 | 0.2 | 2.6 | 10.8 | 14.1 | 5.6 / 20.8 / 4.6 / 14.8 | 0.1 | 15,965 | 1.32 | 15 MB |
| `big/godot-win64.exe` | 138,419 | 19,388,138 | 29.6 | 1,183 | 13,796 | 15,085 | 7,266 / 35,317 / 4,933 / 32,944 | 360.0 | 10,033 | 1.41 | 696 MB |
| `big/node` | 104,144 | 10,045,038 | 68.5 | 1,485 | 5,456 | 7,062 | 2,916 / 13,924 / 1,995 / 13,232 | 135.4 | 19,089 | 1.84 | 495 MB |

Not understood (counts over all functions):

| Binary | Unlifted instructions | Top mnemonics | Unresolved indirect jumps | Unknown block ends | Unproven jump tables | C gotos | Labels | Internal errors |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `small/m-gcc-O2` | 0 | - | 2 | 0 | 0 | 1 | 1 | 0 |
| `small/m-pe-O2.exe` | 1,897 | fld 446, fstp 406, fxch 241, fmul 198, fadd 124 | 0 | 0 | 0 | 861 | 435 | 0 |
| `small/cpp-gcc-O2` | 0 | - | 3 | 0 | 0 | 85 | 56 | 0 |
| `bin/sqlite-gcc-O2` | 0 | - | 55 | 0 | 0 | 9,960 | 4,567 | 0 |
| `bin/sqlite-clang-O2` | 0 | - | 84 | 0 | 0 | 9,605 | 4,458 | 0 |
| `bin/sqlite-pe-O2.exe` | 1,897 | fld 446, fstp 406, fxch 241, fmul 198, fadd 124 | 84 | 0 | 0 | 10,514 | 4,868 | 0 |
| `bin/lua-gcc-O2` | 23 | fld 8, fstp 7, fnstsw 4, fprem 4 | 8 | 0 | 5 | 1,786 | 666 | 0 |
| `bin/lua-pe-O2.exe` | 2,442 | fld 615, fstp 556, fxch 287, fmul 224, fadd 137 | 11 | 0 | 31 | 4,704 | 1,428 | 0 |
| `bin/minigzip-gcc-O2` | 0 | - | 2 | 0 | 0 | 556 | 272 | 0 |
| `big/godot-win64.exe` | 3,491 | fstp 704, fld 589, movq 462, paddw 262, fnstsw 240 | 6,054 | 1 | 339 | 427,048 | 207,781 | 0 |
| `big/node` | 105,689 | vpclmulqdq 18193, vpxorq 16796, vaesenc 15631, vbroadcastf64x2 6864, vpternlogq 6325 | 3,823 | 1 | 712 | 305,029 | 136,810 | 0 |
<!-- status:end -->

## Validity

`fast-decomp selfcheck` (IR verifier after lift, after SSA construction and after simplification;
V3 equivalence of the lifted and the optimized IR on 4 random states; region-tree verifier) on
every x86-64 binary of `small/` and `bin/` passes with 0 verification failures and 0 internal
errors (the 17 binaries, 18,839 functions; `cargo test -p fd-pipeline --test corpus` with
`FD_CORPUS` checks the brief's list on every run). `selfcheck --sample 20000` on
`big/godot-win64.exe`: 20,000 functions (2.7 M machine instructions), all pass, 5.1 s.

## Known problems

- **The output is IR, not C.** Until `fd-emit` lands the text of a function is its optimized SSA
  IR: 1.0 GB for `node`, 1.7 GB for godot, and emitting it is 40 % of the thread time.
- **Call plumbing dominates the IR** (`calldef`, `param`, `entryreg`: every call snapshot reads all
  candidate argument registers) until `fd-analysis` narrows calls; summaries are scheduled and
  delivered (`callee summaries: N seen, 0 missing`) but carry nothing yet.
- **Gotos.** godot: 427,048 C gotos for 1.5 M `if`s; most come from stack and call noise that
  analysis will remove, the rest from the causes listed in STRUCTURE.md section 5.
- **Unlifted instructions**: x87 and MMX in the mingw runtime and godot; AVX-512 in `node`
  (105,689, mostly crypto code: `vpclmulqdq`, `vpxorq`, `vaesenc`).
- **Unresolved indirect jumps**: tail calls through function pointers (godot 6,054, node 3,823);
  discovery does not prove them (DISCOVERY.md, "Known misses").
- The IR text printer of `fd-ir` allocates its named-set table once per function (the only
  per-function allocation of a worker in steady state).
