# MSVC inputs with ground truth

Six executables of five official MSVC x64 releases, each with the PDB of exactly that build and
the source at the release's tag: what the next steps (measuring the output on C++/MSVC,
recognising statically linked library code, deeper C++ support) are measured against. How to
get them: [CONTRIBUTING.md](CONTRIBUTING.md#msvc-and-src-msvc-msvc-releases-with-their-pdbs-and-sources)
(`scripts/corpus/fetch_msvc.py`). This page says what each input is (measured), what fast-decomp
does with it today, the ground-truth scripts, a survey of where library signatures could come
from, and (section 7) what fast-decomp and Ghidra recover from three of them without the PDB. All numbers were measured on 2026-11-28 with fast-decomp at `47896e5` (release build) on the
6-core VM; the scripts' commands are given with each table.

## 1. The inputs

| Input | Version, tag | Executable | Code (`.text`) | PDB | Toolset (link.exe; the program's own objects) | Runtime | RTTI | Licence |
| --- | --- | ---: | ---: | ---: | --- | --- | --- | --- |
| `openttd-14.1/openttd.exe` (primary game) | 14.1, `14.1` | 15,112,712 | 11,640,288 | 160,813,056 | 14.38.33135 (VS 2022 17.8); cl 19.38.33135 | static `/MT` | on (1,158 of 1,158 vftables have a locator) | GPL-2.0 |
| `openrct2-0.5.7/openrct2.exe` (game) | 0.5.7, `v0.5.7` | 19,603,232 | 12,684,412 | 89,985,024 | 14.51.36260; cl 19.51.36260 with `/GL` (LTCG) | static | on (685 of 685) | GPL-3.0 |
| `gzdoom-4.7.1/gzdoom.exe` (game) | 4.7.1, `g4.7.1` | 9,138,688 | 6,528,400 | 63,959,040 | 14.29.30136 (VS 2019 16.11); cl 19.29.30136 | static | on (810 of 810) | GPL-3.0 |
| `sumatrapdf-3.6.1/SumatraPDF-3.6.1-64.exe` | 3.6.1, `3.6.1rel` | 20,292,984 | 6,899,024 | 54,153,216 | 14.44.35224 (VS 2022 17.14); cl 19.44.35224 `/GL /O1` | static | **off** for its own code (`/GR-` in 832 objects): 213 of 588 vftables without a locator | GPL-3.0 |
| `obs-studio-33.0.3/obs64.exe` | 33.0.3, `33.0.3` | 5,609,232 | 3,418,927 | 46,739,456 | 14.44.35230, no Rich record (`/EMITTOOLVERSIONINFO:NO`); cl 19.44.35230 `/GL` | **DLLs `/MD`** (`VCRUNTIME140(_1)`, `MSVCP140`, `api-ms-win-crt-*`) | on (426 of 426) | GPL-2.0 |
| `obs-studio-33.0.3/obs-browser-page.exe` (small) | 33.0.3 | 838,416 | 628,888 | 15,577,088 | 14.44.35230, no Rich record; CEF's wrapper library cl 19.51.36260 | static | mixed (`/GR-` in 139 objects): 225 of 288 vftables without a locator | GPL-2.0 |

Toolsets come from the Rich record (product id and build of every tool that made an object), the
linker version of the optional header, and the PDB's `S_COMPILE3` record of every object and
`LF_BUILDINFO` command line of every compiled object; runtime from the imports; RTTI from the word
before each vftable (a complete object locator: signature 1 and its own RVA). The runtime
libraries inside are of other builds: OpenTTD's `libcmt`/`libvcruntime`/`libcpmt` objects cl
19.38.33030 and the UCRT's 19.30.30795; OpenRCT2 19.50.35721 and UCRT 19.38.33145; GZDoom 19.29.30034
and UCRT 19.13.26213; SumatraPDF, both OBS programs 19.44.35207 (and UCRT 19.38.33145 in the two
static ones). Four toolset versions, 14.29, 14.38, 14.44 and 14.51: Visual Studio 2019 and 2022
(by their version numbers) and the 14.5x toolset after VS 2022's last, 14.44 (Visual Studio 2026's
by its numbering: inferred, the files do not name the product).

**Verified** for each: Microsoft's linker (Rich record, or for OBS the PDB's `S_COMPILE3` records
of cl.exe and link.exe, whose command line has `/EMITTOOLVERSIONINFO:NO`); the PDB's GUID and age
equal the CodeView record's (`msvcpe.py match`); the source: the tag's commit hash is in the
executable (OpenTTD `61342620…`, OpenRCT2 `44472e4ff8`, GZDoom `107ff702…`, SumatraPDF
`16c59fde…`; OBS: the version strings `33.0.3` and, for `obs-browser-page.exe`, `2.27.6` of the
`plugins/obs-browser` submodule at the tag), every source file of the program's own code named by
the line records exists in the checkout apart from files generated at build time, and of up to
300 sampled own functions per input, 70 to 100 % have their name written in that file within
their line range, the misses being names that macros build (table in section 4).

### Measured from the PDB

`python3 scripts/pdb_truth.py EXE PDB --summary [options of the input's README]`. Classes of
functions: **own** (the program's objects), **std** (own objects, but a name of the C++ standard
library or a runtime helper: `std::`, `stdext::`, `Concurrency::`, `__std_`, ...: template
instances and inline functions compiled into the program), **third-party** (objects from other
static libraries, vcpkg's or bundled ones, and own objects under the input's third-party source
directories), **crt** and **cxx** (objects from the toolset's or the Windows SDK's libraries:
`libcmt`, `libucrt`, `libvcruntime`, `msvcrt` (the static part of `/MD`), `oldnames` → crt;
`libcpmt`, `msvcprt`, `libconcrt` → cxx), **import** (import thunks).

| | OpenTTD | OpenRCT2 | GZDoom | SumatraPDF | obs64 | obs-browser-page |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| functions (procedure records and code publics) | 112,880 | 31,110 | 20,921 | 17,179 | 12,528 | 3,532 |
| own | 57,323 | 19,270 | 16,063 | 2,630 | 9,363 | 285 |
| std (in own objects) | 46,091 | 2,909 | 646 | 12 | 1,561 | 130 |
| third-party | 3,144 | 7,438 | 1,988 | 13,119 | 417 | 2,223 |
| crt / cxx | 4,350 / 1,622 | 1,286 / 193 | 1,082 / 1,126 | 1,161 / 117 | 69 / 53 | 736 / 118 |
| import thunks | 350 | 14 | 16 | 140 | 1,065 | 40 |
| bytes: own / std / third-party | 7.39 M / 2.09 M / 0.56 M | 8.41 M / 0.57 M / 3.13 M | 4.66 M / 0.12 M / 1.00 M | 0.76 M / 0.01 M / 4.73 M | 2.82 M / 0.30 M / 0.16 M | 77 K / 21 K / 350 K |
| bytes: crt / cxx | 555 K / 199 K | 371 K / 25 K | 253 K / 133 K | 264 K / 14 K | 4.8 K / 9.0 K | 147 K / 11 K |
| compiler-made (funclets, initializers, deleting destructors) | 26,194 | 9,588 | 5,861 | 1,866 | 6,139 | 704 |
| with a prototype (type record) | 93,345 | 23,950 | 17,063 | 15,684 | 6,176 | 3,121 |
| with line records | 89,323 | 22,615 | 15,071 | 15,204 | 5,751 | 3,011 |
| classes with vftables (vftables) | 1,109 (1,158) | 678 (685) | 795 (810) | 576 (588) | 316 (426) | 198 (288) |
| class records with a vftable in the types | 1,179 | 967 | 1,391 | 984 | 714 | 509 |
| identical code folding: addresses with several names / names | 13 / 27 | 1,411 / 6,560 | 1,166 / 6,236 | 885 / 5,657 | 1,618 / 13,507 | 253 / 2,125 |
| link options | `/DEBUG /INCREMENTAL:NO /LTCG` (no `/OPT`: REF and ICF off) | `/LTCG:incremental /OPT:REF,ICF,NOLBR` | `/DEBUG /INCREMENTAL /OPT:REF,ICF` | `/LTCG /OPT:REF,ICF` | `/LTCG /OPT:REF,ICF /Brepro` | same as obs64 |
| compile options (objects) | `/O2 /Ob1 /EHsc /GR /MT` (RelWithDebInfo) | `/Ox` or `/O2`, `/GL`, `/EHsc`, `/GR` (27 `/GR-`) | `/O2 /Ob2 /EHsc /GR` | `/O1 /GL /GR-` (450 `/GR`), `/EHsc` in 570 | `/O2 /Ob2 /GL /EHsc /MD` | `/O2 /EHsc /MT`, 139 `/GR-` |
| exception model: `.pdata` records per handler | FH4 5,442, `__GSHandlerCheck_EH4` 2,462, FH3 11, SEH 120 | FH4 2,942, FH3 9, SEH 86 | FH4 3,254, SEH 79 | FH4 917, `_EH4` 408, FH3 9, SEH 89 | FH4 1,226, `_EH4` 941, SEH 6 | FH4 792, FH3 8, SEH 60 |

Notes. Folding counts the `??_E`/`??_G` deleting destructor alias of one class once (OpenTTD has
1,013 such aliases and, without `/OPT:ICF`, 13 real folds). FH3 (`__CxxFrameHandler3`) occurs only
in runtime objects. Functions without line records are compiler-made (unwind funclets
`` `f'::`1'::dtor$N``, atexit destructors, implicit destructors) or come from objects compiled
without debug information. **Code without function records**: objects compiled without debug
information keep only the publics of their external functions; their static functions are in
no record: GZDoom 229,470 bytes (its bundled `glslang`, `jpeg` objects), SumatraPDF 1,103,009
(`dav1d`'s assembly, `mupdf-libs`), obs64 53,144; under 600 bytes in the others.

## 2. What fast-decomp does with them

Failures first. Reproducers use the paths of `$FD_CORPUS/msvc/`.

1. **`selfcheck` fails on one function in three inputs** (the same with `--no-debug` and
   `--exact`; 202,967 of the six inputs' 202,970 functions pass):
   - OpenRCT2, `BrotliBuildCodeLengthsHuffmanTable` (brotli, C): `verify(stack): run 0 (seed
     0x140b74450, scribble false): event 400: stores of different values or widths`, `store
     0xfffe0401:32 at 0x8133` against `0xfffd0401:32`. `fast-decomp decompile
     openrct2-0.5.7/openrct2.exe --address 0x140b74450 --verify`.
   - SumatraPDF, `sub_1400a5d64` (dav1d's hand-written AVX2 assembly, `ipred_avx2_asm.obj`, no
     PDB record; 8 unlifted `vpgatherdq`/`vpermd`): `verify(emit): frame: an access of 16 bytes
     at entry sp +0x2b reaches beyond the object at +0x28 (8 bytes, a stack parameter)`.
     `fast-decomp decompile sumatrapdf-3.6.1/SumatraPDF-3.6.1-64.exe --address 0x1400a5d64 --verify`.
   - obs64, `std::_Partition_by_median_guess_unchecked<OBS::PluginManagerWindow::Entry *, …>`:
     `verify(summary): trunc reads entry r9 (at 0x1400b8c10) but the summary does not`.
     `fast-decomp decompile obs-studio-33.0.3/obs64.exe --address 0x1400b8be0 --verify`.
2. **Discovery misses PDB functions** (`pdb_truth.py --fast-decomp`, then each missed entry asked
   with `disasm --address` through `serve`): of the PDB's non-import functions, found at their
   entry: OpenTTD 112,317 of 112,530, OpenRCT2 30,955 of 31,096, GZDoom 20,782 of 20,905,
   SumatraPDF 16,992 of 17,039, obs64 11,382 of 11,463, obs-browser-page 3,470 of 3,492. The
   rest:
   - **taken into another function** (OpenTTD 195, OpenRCT2 132, GZDoom 121, SumatraPDF 46,
     obs64 81, obs-browser-page 22; most of 32 bytes or less): a leaf function reached only by
     a tail jump becomes blocks of the jumping function. Half the jumpers are unwind funclets
     (`lea rcx, [rdx+38h]; jmp ~_Tidy_guard`; obs64: 77 of 81), the others ordinary functions:
     `fast-decomp disasm openttd-14.1/openttd.exe --address 0x140694be0` prints
     `GroundVehicle<RoadVehicle,1>::DoUpdateSpeed` (114 bytes) as part of
     `?UpdateSpeed@RoadVehicle@@QEAAHXZ @ 0x140804ec0`; `fast-decomp disasm
     obs-studio-33.0.3/obs-browser-page.exe --address 0x140005300` prints a `_Tidy_guard`
     destructor inside the funclet `` `dynamic initializer for 'exposedFunctions''::`1'::dtor$58``.
     The function, its name and its prototype are lost.
   - **no function at the entry** (OpenTTD 18, OpenRCT2 9, GZDoom 2, SumatraPDF 1): 11 of them
     start with `66 90` (`xchg ax, ax`, the 2-byte first instruction MSVC writes for hot
     patching) and the gap scan starts the function 2 bytes late: `Train::GetNextUnit` at
     0x1401c0d20 is `sub_1401c0d22` (`fast-decomp functions openttd-14.1/openttd.exe --name
     sub_1401c0d22`), without its PDB name.
   - The functions fast-decomp finds that the PDB has no entry for are in code without records
     (GZDoom 1,032 all third-party, SumatraPDF 4,151, obs64 186); OpenTTD's 45 and OpenRCT2's 30
     were not all examined (10 of OpenTTD's are the late starts above).
   - The PDB's function addresses are not used as discovery hints: `functions` gives the same
     functions with and without the PDB (OpenTTD 112,712 both).
3. **Microsoft's own PDBs are refused** (found while surveying, section 5): `vcruntime140.dll`
   14.44.35211's PDB from the symbol server has information-stream age 7 against the
   executable's 1; its DBI stream's age is 1. `fast-decomp info vcruntime140.dll --pdb
   vcruntime140.amd64.pdb`: `does not match the image: … age 1, the PDB is … age 7`. The rule in
   [NAMES.md](internals/NAMES.md) section 4 compares the information stream's age; the linker
   writes the same age into the DBI stream and the CodeView record, and tools that rewrite a PDB
   (the symbol server's processing) increase the information stream's (`ucrtbase.pdb`: 3 for 1).
4. **The GUID is printed in byte order**: `info` prints `guid 508e2e8d5b71d54c90135d99e9eb7109`
   for the GUID Windows writes `8D2E8E50-715B-4CD5-9013-5D99E9EB7109` (and symbol servers file
   under `8D2E8E50715B4CD590135D99E9EB71091`): the first three fields are little-endian.
5. **Unresolved indirect jumps**: SumatraPDF 291; of the 450 `unresolved-indirect-jump`
   diagnostics of its export, 434 fall in dav1d's assembly (`movsxd rax, [r11+r9*4]; add rax, r11; jmp rax`, tables relative to their
   own address); OpenRCT2 80 (not looked at); OpenTTD 11, GZDoom 5, obs64 25, obs-browser-page 0.
6. **Classes without RTTI**: of the vftables without a locator, fast-decomp's class model has a
   table at the address for 199 of 213 (SumatraPDF) and 96 of 225 (obs-browser-page, CEF's
   wrapper classes); of those with RTTI, all (6 inputs). Measured from `classes.tsv` of the
   export against the PDB's `` `vftable' `` symbols.

| | OpenTTD | OpenRCT2 | GZDoom | SumatraPDF | obs64 | obs-browser-page |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `info`: functions / import thunks | 112,712 / 412 | 30,999 / 56 | 21,829 / 67 | 21,289 / 42 | 12,631 / 2,023 | 3,510 / 59 |
| jump tables (heuristic bound) / unresolved jumps | 534 (78) / 11 | 1,393 (77) / 80 | 513 (11) / 5 | 77 (63) / 291 | 317 (6) / 25 | 43 (7) / 0 |
| `info` wall time without / with the PDB | 0.43 / 3.30 s | 0.39 / 0.91 s | 0.24 / 0.57 s | 0.20 / 0.46 s | 0.18 / 0.28 s | 0.08 / 0.14 s |
| PDB reader: functions (with parameters), data; time | 112,880 (93,433), 27,518; 2.73 s | 31,110 (24,174), 23,745; 0.51 s | 20,921 (14,370), 38,641; 0.33 s | 17,179 (15,691), 25,204; 0.24 s | 12,528 (7,242), 13,740; 0.11 s | 3,532 (3,087), 2,788; 0.03 s |
| functions named from the PDB | 112,255 | 30,913 | 20,730 | 17,090 | 10,422 | 3,451 |
| `export` without the PDB: s, peak RSS, bytes | 5.86 s, 382 MB, 210 M | 4.43 s, 219 MB, 146 M | 2.79 s, 252 MB, 89 M | 3.33 s, 176 MB, 94 M | 2.37 s, 267 MB, 49 M | 0.31 s, 42 MB, 11 M |
| `export` with the PDB | 9.72 s, 545 MB, 342 M | 5.42 s, 271 MB, 190 M | 3.19 s, 275 MB, 105 M | 3.20 s, 207 MB, 105 M | 2.67 s, 314 MB, 65 M | 0.35 s, 49 MB, 16 M |
| internal errors, verify failures (export) | 0, 0 | 0, 0 | 0, 0 | 0, 0 | 0, 0 | 0, 0 |
| likely-withdrawn | 17 | 40 | 191 | 32 | 1 | 0 |
| `selfcheck` (`tools/heavy -m 6G`, 6 jobs) | PASS, 34.2 s | **FAIL** 1, 29.4 s | PASS, 26.8 s | **FAIL** 1, 35.6 s | **FAIL** 1, 20.7 s | PASS, 1.7 s |

`info` describes every input (sections, imports, the PDB found next to the executable by the file
name of the CodeView record, the debug names read). The PDB reader agrees with `msvcpe.py`
exactly: the same function count for every input, and every name it gives a function is one of
the PDB's names at that address (no notes, no failure; `cargo run --release -p fd-names --example
debug_names -- PDB --functions`). Where several names share an address (folding) it takes one of
them; `pdb_truth.py` lists the first in sort order and the count. The PDB costs OpenTTD 2.7 s of
a 9.7 s export (a 160 MB PDB).

## 3. The ground-truth scripts

All read the files as data (standard library only, `python3 -I` is enough) on
`scripts/msvcpe.py`, which parses the PE (Rich record, imports, CodeView record, load
configuration, `.pdata`, relocations) and the PDB (MSF directory, information and DBI streams,
module list with object and library, section contributions, module symbols, publics, C13 line
records, TPI and IPI records for prototypes and command lines), independently of
fast-decomp's reader. `python3 scripts/msvcpe.py pe EXE | pdb PDB | match EXE PDB` prints the
facts. A PDB matches when its GUID equals the CodeView record's and its information or DBI
stream's age equals the record's age.

- **`scripts/pdb_truth.py EXE PDB [--third-party F,...] [--own-libs L,...] [--fast-decomp FD]
  [--summary | --json]`**: one line per function: address, size, kind, class, std, undecorated
  name, decorated name (`+N` other names at the address), fast-decomp's demangled form, prototype
  (from the type record: `void __cdecl Window::OnPaint(void)`; MSVC records no parameter names in
  types), source file and first-last line, module, and whether fast-decomp's `functions` has it
  (`entry`, `inside`, `missed`). The summary has every number of section 1. What fast-decomp's CLI
  gives (`functions --json`: the name it took from the PDB, its demangled form) is used; the PDB's
  sizes, modules, line records, prototypes in bulk and functions it did not discover come from
  `msvcpe.py`. 5 to 8 s on OpenTTD.
- **`scripts/pdb_lines.py EXE PDB --address VA ... | --all | --summary [--src DIR] [--check N]`**:
  the file and line of an address (the nearest line record at or before it within its function),
  every line record, or coverage and the check against the source tree. Inlined code is
  attributed to the line of its call (inline-site records are not read).
- **`scripts/libsig_survey.py [--details DIR] INPUT_DIR ...`**: section 5.
- **`scripts/bench/msvc_measure.py NAME`**, **`scripts/bench/msvc_report.py`**,
  **`scripts/bench/vcall_check.py NAME`**, **`scripts/review_sample.py NAME COUNT`**: section 7 (the
  two tools' output against the PDB, the tables, the hand-check sample of virtual calls, the files
  for independent reviews). `msvcpe.TypeInfo` reads type sizes, class members (flattened to scalar
  members at offsets) and the x64 argument positions of a prototype from the TPI stream.
- **`scripts/corpus/fetch_msvc.py`**: [CONTRIBUTING.md](CONTRIBUTING.md#msvc-and-src-msvc-msvc-releases-with-their-pdbs-and-sources).

The `--third-party` and `--own-libs` of each input are in its `README` and `input.json`: OpenTTD
`\3rdparty\`; OpenRCT2 `\thirdparty\` and own libraries `libopenrct2,libopenrct2ui`; GZDoom
`\libraries\,\thirdparty\`; SumatraPDF `\ext\,\mupdf\` and `utils`; OBS `\deps\,\json11\` and
`idian`.

## 4. Source lines

`python3 scripts/pdb_lines.py EXE PDB --summary --src $FD_CORPUS/src-msvc/NAME --check 300`:

| | OpenTTD | OpenRCT2 | GZDoom | SumatraPDF | obs64 | obs-browser-page |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| own functions with line records | 38,056 of 57,323 | 11,510 of 19,270 | 12,063 of 16,063 | 2,483 of 2,630 | 4,286 of 9,363 | 137 of 285 |
| the program's files named / found in the checkout | 989 / 830 (159 generated) | 729 / 729 | 627 / 625 (2 generated) | 144 / 144 | 443 / 261 (182 generated) | 5 / 5 |
| sampled functions whose name is in their line range | 299 of 300 | 300 of 300 | 238 of 300 (+22 macro-built) | 300 of 300 | 291 of 300 | 19 of 27 |

On the primary game, 89,323 of the 112,880 functions have a source file and line range (66 % of
the own functions; 94.5 % of the std instances, 99 % of the runtime's); the rest are
compiler-made. The sample's misses are names that macros build (GZDoom's `CCMD(x)` → `Cmd_x`,
`DEFINE_ACTION_FUNCTION` → `AF_Class_Name`, OpenTTD's `DECLARE_ENUM_AS_BIT_SET` operators, CEF's
`IMPLEMENT_REFCOUNTING` methods in obs-browser-page); the
"generated" files are under the build directory (OpenTTD's `rev.cpp` and script API wrappers,
OBS's Qt `moc` and `ui` files).

## 5. Survey: library signatures

**How much is runtime code** (crt + cxx by the PDB, share of `.text`): OpenTTD 5,972 functions,
753,957 bytes (6.5 %); OpenRCT2 1,479, 395,940 (3.1 %); GZDoom 2,208, 386,008 (5.9 %); SumatraPDF
1,278, 277,987 (4.0 %); obs64 122, 13,792 (0.4 %, `/MD`: only the static part of `msvcrt.lib`);
obs-browser-page 854, 158,031 (25.1 %). Standard-library templates compiled into the program's
own objects are more: OpenTTD 46,091 functions, 2.09 MB.

**Byte-identical across executables** (`python3 scripts/libsig_survey.py $FD_CORPUS/msvc/*`):
the runtime functions two executables have under the same decorated name, compared after masking
the rel32 of calls and jumps, every RIP-relative displacement and the bytes at base relocations
(instructions by `objdump`). "Same build" means both objects were compiled by the same cl build
(`S_COMPILE3`), that is the same library release.

| A | B | same name | identical | same build: identical / pairs | other builds: identical / pairs | B's functions ≥ 16 bytes matched by A's hashes / named right |
| --- | --- | ---: | ---: | --- | --- | --- |
| SumatraPDF | obs-browser-page | 769 | 738 | 738 / 769 | – | 669 of 736 / 647 |
| OpenRCT2 | SumatraPDF | 992 | 828 | 735 / 761 (UCRT 19.38.33145) | 93 / 231 (14.50 against 14.44) | 750 of 1,114 / 722 |
| OpenRCT2 | obs-browser-page | 728 | 582 | 495 / 510 | 87 / 218 | 518 of 736 / 501 |
| SumatraPDF | obs64 (`/MD`) | 76 | 71 | 71 / 76 | – | 53 of 90 / 51 |
| obs64 | obs-browser-page | 60 | 57 | 57 / 60 | – | 47 of 736 / 42 |
| OpenTTD (14.38) | OpenRCT2 (14.50) | 1,163 | 637 | – | 637 / 1,163 | 542 of 1,293 / 532 |
| OpenTTD (14.38) | SumatraPDF (14.44) | 1,034 | 651 | – | 651 / 1,034 | 566 of 1,114 / 550 |
| OpenTTD (14.38) | GZDoom (14.29) | 961 | 507 | – | 507 / 961 | 488 of 1,894 / 416 |
| GZDoom (14.29) | OpenRCT2 (14.50) | 889 | 308 | – | 308 / 889 | 279 of 1,894 / 227 |

Reading: with the same library build, 93 to 97 % of the shared runtime functions are the same
bytes after masking (the others were not examined; jump tables inside a function, which hold
image-relative offsets, are not masked); a hash from one program finds 91 % of another's runtime functions of
16 bytes or more and names 97 % of those correctly. Across library builds it falls with the
distance: 55 to 63 % identical between 14.38 and 14.44/14.50, 35 to 53 % against VS 2019's 14.29.
Signatures are specific to the library build: one set per toolset release is needed.
Measured on the DLL builds too (`vcruntime140.dll` and `msvcp140.dll` 14.44.35211, below,
against the static 14.44.35207 runtime of SumatraPDF): of the functions with the same name, 103
of 141 (`vcruntime`) and 58 of 80 (`msvcp`) identical after masking.

**Other signature sources, reachable from this machine:**

| Source | Reachable | What it gives | Terms |
| --- | --- | --- | --- |
| Microsoft's public symbol server, `msdl.microsoft.com/download/symbols` | yes (redirects to `*.blob.core.windows.net`) | by GUID and age: `vcruntime140.amd64.pdb` (1.3 MB, 85 modules, 330 functions, 325 with procedure records, 134 KB of types), `msvcp140.amd64.pdb` (5.8 MB, 186 modules, 1,806 functions, 1,757 with procedure records, 995 KB of types), `ucrtbase.pdb` (2.8 MB, 906 modules, 5,038 functions, 1,236 with procedure records, no types), for the DLLs of conda-forge's `vc14_runtime` 14.44.35211 and `ucrt` 10.0.26100 (`conda.anaconda.org`: the DLLs are the redistributable Visual C++ runtime). Information-stream age 7 and 3 against the DLLs' 1 (section 2, item 3) | Microsoft's symbol server terms; the DLLs are redistributable under the Visual C++ redistributable licence |
| MSVC static libraries (`libcmt.lib`, `libcpmt.lib`, `libvcruntime.lib`, `libucrt.lib`) | the Visual Studio channel manifests (`aka.ms/vs/17/release/channel`, `…/18/stable/channel`) and `download.visualstudio.microsoft.com` answer; not downloaded | the very objects linked into `/MT` programs, per toolset release | Visual Studio / Build Tools licence: not redistributable; using them needs accepting it |
| Ghidra 12.2's Function ID databases (`Ghidra/Features/FunctionID/data/` in the installation) | on disk | `vs2012_x64.fidbf` 17,973,248 bytes, `vs2015_x64` 19,939,328, `vs2017_x64` 10,682,368, `vs2019_x64` 15,269,888, `vsOlder_x64` 28,557,312, and the `_x86` ones; no VS 2022 or 2026; `common_symbols_win64.txt`, `building_fid.txt` (how they were built: Visual Studio debug and release libraries) | Apache 2.0 (the module's `LICENSE.txt` lists no third-party files) |
| zig 0.17.1's mingw-w64 (`~/.local/opt/zig`) | on disk | mingw-w64 15.0 sources (18 MB); a first `x86_64-windows-gnu` C and C++ build makes `libmingw32.lib` (10.4 MB, 440 members, 681 global text symbols by `nm`), LLVM's `libc++`/`libc++abi`, `compiler_rt`, import libraries, compiled by clang 22.1.8 (50 s per first build, 102 MB of cache) | mingw-w64: ZPL 2.1 with public-domain, BSD and LGPL parts |

The Function ID format, as far as Ghidra's own sources and notes say (`FunctionID-src.zip`,
`building_fid.txt`; not reverse-engineered): a Ghidra packed database with tables of libraries,
functions (per function a `FidHashQuad`: the number of code units hashed, a 64-bit full hash, a
specific hash over additional code units), strings and parent/child relations; hashes over
instructions with address operands masked, computed by Ghidra's own disassembly, with auto-fail,
force-relation and force-specific flags set by `RemoveFunctions.java`. Reading them needs
Ghidra's database code; they cover VS 2019 at the newest, which only GZDoom 4.7.1 of this corpus
uses.

mingw-w64 objects for the Godot editor in the corpus: Godot 4.3's executable holds the strings
`GCC: (GNU) 13.2.1 20230728 (Fedora MinGW 13.2.1-5.fc39)` (138), `GCC: (GNU) 14.1.1 20240607
(Fedora MinGW 14.1.1-3.fc40)` (241) and `GCC: (Rev3, Built by MSYS2 project) 14.1.0` (496): its
runtime is GCC-compiled mingw-w64 with libstdc++, while zig builds the same C sources with clang
and LLVM's libc++. Byte signatures from zig's build were not measured against Godot.

## 6. Tried and rejected

| Candidate | Why not (measured) |
| --- | --- |
| Warzone 2100 4.7.0 | a symbols archive exists, but `warzone2100.exe` has no Rich record and linker version 14.0, what LLVM's lld-link writes (inferred, the PDB was not read); the archive is 393 MB |
| PCSX2 2.9.201 | symbols archive, but 712 objects of `pcsx2-qt.pdb` are by clang 22.1.3 and the linker is LLVM's (clang-cl) |
| GZDoom 4.14.2 | MSVC 14.37, the PDB matches (`gzdoom-4-14-2-windows-pdb.7z`); replaced by 4.7.1 for a VS 2019 toolset |
| OpenXRay (S.T.A.L.K.E.R. engine) | symbol archives only for a 2023 nightly; its `License.txt` calls it a derivative of the original X-Ray Engine sources under GSC Game World's EULA and fan-content guidelines, not an open-source licence |
| PPSSPP 1.20.4 | MSVC 14.44, no PDB in the release |
| Luanti 5.18.0, Cemu 2.6, DOSBox Staging 0.84 alpha, OpenJK, SDL 3.4.20, Azahar 2127.1 | no PDB in the release archives |
| UZDoom 5.0.3 | the stable releases have no PDB (only the preview builds) |
| OpenMW 0.51.0 | an NSIS installer, no Windows PDB (debug symbols only for Linux) |
| 0 A.D. 0.28.0 | `releases.wildfiregames.com` has only 32-bit Windows installers |
| Dolphin | `dl.dolphin-emu.org` answers 403 from this machine |
| OBS Studio 33.0.3 `obs64.exe` as the small input | 5.6 MB, over 5 MB: `obs-browser-page.exe` is the small one |
| ninja 1.12.1 (`big/ninja-msvc-nortti.exe`) | no PDB published |

Not checked: ScummVM, mGBA, xemu, Aseprite. WinMerge 2.16.60.2 publishes an x64 executable
archive and a `-x64-pdb.7z` (11 MB) on GitHub: not downloaded, the set was full; a candidate for
another code base.

Disk: `msvc/` 479 MB, `src-msvc/` 661 MB.

## 7. Measured against the PDB

> **These tables are a snapshot of 2026-11-28 (fast-decomp at `b1727a5`).** The ranked list
> below led to fixes that are in `main` since: the signatures and call lists (results, variadic
> functions, lost and invented arguments, stack arguments), calls proven not to return, Control
> Flow Guard's dispatch, lost functions, library recognition and the class work. Section 8 gives
> the independent reviews before and after, and the measures that were taken again. The tables
> of this section have not been regenerated.

What fast-decomp and Ghidra 12.2 recover from three of these executables when they are given
**no PDB** (the case of a shipped game), against the truth in the PDB and the source. Both tools
read the executable alone (copied without its PDB: `run.py prepare`); Ghidra's log says
`Skipping PDB processing: failed to locate PDB file in configured locations`, fast-decomp's
export was run with `--no-project` and finds no PDB. The PDB is read only by the measuring
scripts. Measured on 2026-11-28 on the 6-core VM, with fast-decomp at `b1727a5` (`main` when this
measurement started; release build) and Ghidra 12.2 at its defaults.

**Inputs and runs.** OpenTTD 14.1 (the development input: fast-decomp was developed while
reading its output; Ghidra's text is the run `ghidra-4` of [BENCHMARK.md](BENCHMARK.md), kept),
GZDoom 4.7.1 (Visual Studio 2019's toolset, for which Ghidra ships Function ID data) and
OpenRCT2 0.5.7 (link-time code generation and identical-code folding); GZDoom and OpenRCT2 are
new to fast-decomp. fast-decomp: `run.py fd NAME` (`export FILE --out DIR --jobs 6
--no-project`), three runs on the new inputs. Ghidra: `run.py --heap H ghidra NAME --threads 1
--sample-first` under `tools/heavy -m 8G` (8 GB cap, no swap), default analysis, one decompiler
thread (the most that fit the cap on OpenTTD), 3 h limit. Every run is in the Runs table. GZDoom's
first run (3 GB heap, as OpenTTD's) stopped after 8 minutes of analysis with
`java.lang.OutOfMemoryError: Java heap space` in the `StackVariableAnalyzer`; with a 4 GB heap it
finished. A mistake in the driver script ran GZDoom's run 2 and OpenRCT2's run 1 at the same time:
both finished and their outputs are the ones measured; OpenRCT2's run 2 ran alone (beside the other
agents' builds), and a third GZDoom run, alone, was stopped by hand when the machine's load reached
12 to 20 (Caveats). Ghidra is not deterministic here: OpenRCT2's runs 1 and 2 made 21,897 and 21,884
functions, and one of the texts they share differs.

**Definitions** (the same for both tools, applied by the same script, `scripts/bench/msvc_measure.py`,
whose header gives each one in full):

- Classes of functions: `pdb_truth.py`'s (own; std: own objects but a standard-library or runtime
  helper name; third-party; crt; cxx), import thunks left out; one PDB function per address.
- Functions: a PDB function is found when the tool has a function with text at its address
  (Ghidra: status `text`). Starts that are no PDB function: a seeded sample of twelve per tool and
  input classified by hand.
- Signatures, against the PDB's prototype, on the functions both printed (own functions of the
  source; compiler-made ones, names with MSVC's quotes, apart): the x64 argument *positions* of the
  prototype (`this`, a hidden result pointer for a class returned through memory, the parameters;
  `...` not counted) against the printed parameters; void or value (a constructor returns `this`,
  a hidden result its pointer); for a non-static method, whether the first parameter's printed type
  names the method's class. Functions of assembly objects (`memset`) have no real prototype and are
  left out. A declared parameter the code never reads counts as a position: both tools print fewer
  there.
- Call sites: every direct call printed in a function both printed, whose callee has a prototype
  and a single name (folded callees left out): printed arguments against the callee's positions;
  a variadic callee counts as right with at least its fixed positions (apart).
- Classes: the PDB's `vftable` symbols; slots of the primary table counted in the image (entries up
  to the next symbol, at most the class record's vtable shape); names compared after removing
  white space, underscores, `class`/`struct`, calling conventions and the quoted scope of a local
  class (RTTI, the PDB and Ghidra each spell a lambda's enclosing function differently). A method's
  class: the PDB prototype's.
- Fields: fast-decomp's class layouts in `types.h` (the class's own fields and its base chain's) and
  the recovered structures that a printed parameter of a function with exactly the prototype's
  positions points to, against the flattened members of the PDB type (bases and members of class
  type expanded, arrays element by element); Ghidra's structures named after a PDB type
  (`structures.tsv`, written by the post-script after decompile-all on the two new inputs; not for
  OpenTTD's kept run).
- Library names: a name other than the tool's default (`sub_…`, `FUN_…`), right when its last
  component (template arguments, spaces and underscores aside) is one of the PDB's names at the
  address.
- Text counters: `compare.py`'s, on the functions both printed, by class.

The numbers, by `scripts/bench/msvc_report.py` (compact form: [msvc-measure-results.json](msvc-measure-results.json)); "fd" is fast-decomp.

### Functions

| Class: PDB functions | OpenTTD | GZDoom | OpenRCT2 |
| --- | ---: | ---: | ---: |
| own | 57,323: fd 57,235 (99.8 %), Ghidra 27,549 (48.1 %) | 16,063: fd 16,018 (99.7 %), Ghidra 12,342 (76.8 %) | 19,270: fd 19,246 (99.9 %), Ghidra 11,320 (58.7 %) |
| std | 46,091: fd 45,991 (99.8 %), Ghidra 12,332 (26.8 %) | 646: fd 623 (96.4 %), Ghidra 593 (91.8 %) | 2,909: fd 2,862 (98.4 %), Ghidra 2,402 (82.6 %) |
| third-party | 3,144: fd 3,134 (99.7 %), Ghidra 1,663 (52.9 %) | 1,988: fd 1,950 (98.1 %), Ghidra 1,880 (94.6 %) | 7,438: fd 7,404 (99.5 %), Ghidra 6,742 (90.6 %) |
| crt | 4,350: fd 4,340 (99.8 %), Ghidra 2,453 (56.4 %) | 1,082: fd 1,076 (99.4 %), Ghidra 1,070 (98.9 %) | 1,286: fd 1,259 (97.9 %), Ghidra 1,249 (97.1 %) |
| cxx | 1,622: fd 1,617 (99.7 %), Ghidra 836 (51.5 %) | 1,126: fd 1,115 (99.0 %), Ghidra 1,021 (90.7 %) | 193: fd 184 (95.3 %), Ghidra 166 (86.0 %) |
| starts that are no PDB function | fd 45, Ghidra 1 | fd 1,032, Ghidra 418 | fd 30, Ghidra 0 |

### Signatures

| Own functions of the source, both printed | OpenTTD | GZDoom | OpenRCT2 |
| --- | ---: | ---: | ---: |
| compared (of which methods) | 21,883 (9,046) | 9,377 (5,098) | 9,191 (3,488) |
| parameter positions exact | fd 19,194, Ghidra 18,418 | fd 7,642, Ghidra 7,748 | fd 7,752, Ghidra 8,240 |
| fewer | fd 2,557, Ghidra 3,119 | fd 864, Ghidra 1,523 | fd 731, Ghidra 824 |
| more | fd 132, Ghidra 346 | fd 871, Ghidra 106 | fd 708, Ghidra 127 |
| methods: positions exact | fd 7,501, Ghidra 7,298 | fd 4,290, Ghidra 4,617 | fd 2,829, Ghidra 3,077 |
| void or value right | fd 16,745, Ghidra 21,055 | fd 7,720, Ghidra 9,158 | fd 6,397, Ghidra 9,111 |
| a value for `void` | fd 4,269, Ghidra 19 | fd 1,300, Ghidra 19 | fd 2,234, Ghidra 29 |
| `void` for a value | fd 869, Ghidra 809 | fd 357, Ghidra 200 | fd 560, Ghidra 51 |
| methods: `this` of the right class / a base / other / untyped | fd 2,695 / 102 / 46 / 6,203; Ghidra 0 / 0 / 3 / 9,043 | fd 1,514 / 31 / 60 / 3,493; Ghidra 0 / 0 / 33 / 5,065 | fd 2,058 / 4 / 9 / 1,417; Ghidra 0 / 0 / 0 / 3,488 |
| variadic (printed `...`) | 6: fd 0, Ghidra 0 | 41: fd 1, Ghidra 0 | 22: fd 0, Ghidra 0 |

### Call sites

| Direct calls in functions both printed | OpenTTD | GZDoom | OpenRCT2 |
| --- | ---: | ---: | ---: |
| fast-decomp: exact | 148,046 | 60,489 | 113,163 |
| fast-decomp: too few | 3,195 | 1,627 | 2,381 |
| fast-decomp: too many | 1,153 | 6,028 | 7,881 |
| fast-decomp: variadic callee, at least the fixed / fewer | 92 / 0 | 5,199 / 1 | 6,285 / 0 |
| fast-decomp: own functions with a site too few / too many | 1,455 / 143 | 559 / 2,054 | 639 / 1,581 |
| Ghidra: exact | 100,202 | 54,223 | 109,275 |
| Ghidra: too few | 13,066 | 6,144 | 10,085 |
| Ghidra: too many | 9,970 | 720 | 586 |
| Ghidra: variadic callee, at least the fixed / fewer | 90 / 0 | 4,629 / 223 | 5,642 / 94 |
| Ghidra: own functions with a site too few / too many | 5,394 / 4,124 | 2,732 / 230 | 2,841 / 399 |

### Classes

| Classes with vftables (PDB) | OpenTTD: 1,109 | GZDoom: 795 | OpenRCT2: 678 |
| --- | ---: | ---: | ---: |
| fast-decomp: found / named right / slots right | 1,109 / 1,109 / 1,101 | 795 / 783 / 766 | 678 / 673 / 668 |
| Ghidra: found / named right / slots right | - / 1,109 / - | 795 / 783 / 780 | 677 / 677 / 676 |
| fast-decomp: own methods: right class / a base / wrong / none | 4,769 / 121 / 8 / 20,923 | 2,101 / 29 / 4 / 4,269 | 1,859 / 12 / 2 / 4,088 |
| fast-decomp: own free functions put in a class | 8 | 95 | 18 |
| Ghidra: own methods: right class / a base / wrong / none | 0 / 0 / 12 / 25,809 | 0 / 0 / 3 / 6,400 | 0 / 0 / 13 / 5,948 |
| Ghidra: own free functions put in a class | 0 | 0 | 0 |
| fast-decomp: virtual calls in own code, through a named class / a slot number or pointer arithmetic | 955 / 3,247 | 1,127 / 2,699 | 611 / 13,237 |
| Ghidra: virtual calls in own code, through a named class / a slot number or pointer arithmetic | 0 / 3,857 | 0 / 3,487 | 0 / 12,840 |

### Fields

| Fields | OpenTTD | GZDoom | OpenRCT2 |
| --- | ---: | ---: | ---: |
| fast-decomp class layouts: fields; exact / part of a member / wider / no member (beyond the size) | 17,934; 13,493 / 1,635 / 1,714 / 1,092 (605) | 17,598; 8,772 / 2,969 / 2,123 / 3,681 (3,246) | 16,106; 10,510 / 849 / 3,283 / 1,464 (615) |
| fast-decomp class layouts: members of those types covered exactly | 13,493 of 41,969 | 8,772 of 22,079 | 10,510 of 68,566 |
| fast-decomp recovered structures (paired by parameter): fields; exact / part of a member / wider / no member (beyond the size) | 13,252; 10,794 / 335 / 595 / 1,528 (1,370) | 9,835; 7,018 / 379 / 348 / 2,090 (2,000) | 11,222; 7,447 / 641 / 754 / 2,378 (2,189) |
| fast-decomp recovered structures (paired by parameter): members of those types covered exactly | 10,794 of 118,698 | 7,018 of 98,446 | 7,447 of 265,680 |
| Ghidra structures named after a PDB type: fields; exact / part of a member / wider / no member (beyond the size) | not written | 658; 585 / 4 / 47 / 22 (22) | 814; 726 / 4 / 76 / 8 (8) |
| Ghidra structures named after a PDB type: members of those types covered exactly | not written | 585 of 1,566 | 726 of 2,255 |

### Library names

| Runtime functions (PDB): named / name right | OpenTTD | GZDoom | OpenRCT2 |
| --- | ---: | ---: | ---: |
| crt | 4,350: fd 45 / 14; Ghidra 608 / 564 (Function ID 604 / 563) | 1,082: fd 7 / 2; Ghidra 712 / 676 (Function ID 707 / 675) | 1,286: fd 23 / 6; Ghidra 195 / 171 (Function ID 190 / 170) |
| cxx | 1,622: fd 294 / 52; Ghidra 181 / 170 (Function ID 181 / 170) | 1,126: fd 243 / 71; Ghidra 590 / 578 (Function ID 590 / 578) | 193: fd 16 / 6; Ghidra 1 / 1 (Function ID 1 / 1) |
| std | 46,091: fd 1,849 / 346; Ghidra 97 / 77 (Function ID 97 / 77) | 646: fd 111 / 25; Ghidra 7 / 6 (Function ID 7 / 6) | 2,909: fd 570 / 84; Ghidra 7 / 4 (Function ID 7 / 4) |
| own | 57,323: fd 4,942 / 991; Ghidra 40 / 14 (Function ID 17 / 14) | 16,063: fd 2,295 / 229; Ghidra 7 / 3 (Function ID 6 / 3) | 19,270: fd 2,146 / 265; Ghidra 28 / 13 (Function ID 22 / 13) |

### Text counters

| Text counters (fd / Ghidra) | OpenTTD | GZDoom | OpenRCT2 |
| --- | ---: | ---: | ---: |
| own: functions | 27,364 | 12,295 | 11,296 |
| own: lines | 1,073,127 / 1,072,860 | 672,444 / 699,525 | 1,374,494 / 1,236,714 |
| own: tokens | 7,783,331 / 7,385,498 | 5,768,388 / 5,616,824 | 10,217,896 / 9,522,743 |
| own: goto | 9,335 / 8,220 | 11,874 / 9,097 | 26,856 / 28,211 |
| own: casts | 345,599 / 268,110 | 267,386 / 253,640 | 474,076 / 422,007 |
| own: without a goto | 25,162 / 25,087 | 10,143 / 10,412 | 7,173 / 6,487 |
| std: functions | 12,233 | 591 | 2,377 |
| std: lines | 282,812 / 303,645 | 21,759 / 22,102 | 102,212 / 109,352 |
| std: tokens | 2,052,842 / 2,078,463 | 158,677 / 151,011 | 759,505 / 795,936 |
| std: goto | 866 / 958 | 129 / 294 | 720 / 1,261 |
| std: casts | 91,509 / 78,445 | 7,023 / 5,617 | 35,611 / 28,642 |
| std: without a goto | 11,767 / 11,747 | 525 / 495 | 2,101 / 1,867 |
| third-party: functions | 1,652 | 1,864 | 6,565 |
| third-party: lines | 89,069 / 88,451 | 153,612 / 154,132 | 524,697 / 565,510 |
| third-party: tokens | 685,370 / 689,920 | 1,260,078 / 1,253,429 | 4,294,263 / 4,496,064 |
| third-party: goto | 1,146 / 1,042 | 4,128 / 2,984 | 10,979 / 10,243 |
| third-party: casts | 25,020 / 27,717 | 54,636 / 56,673 | 189,474 / 196,866 |
| third-party: without a goto | 1,421 / 1,436 | 1,491 / 1,450 | 4,666 / 4,815 |
| runtime: functions | 3,216 | 2,001 | 1,342 |
| runtime: lines | 141,560 / 144,394 | 72,681 / 77,134 | 74,290 / 75,107 |
| runtime: tokens | 1,015,916 / 1,035,158 | 542,104 / 562,204 | 552,251 / 527,022 |
| runtime: goto | 2,886 / 3,339 | 1,115 / 1,327 | 1,870 / 2,154 |
| runtime: casts | 42,665 / 38,798 | 22,254 / 21,383 | 23,456 / 18,658 |
| runtime: without a goto | 2,737 / 2,561 | 1,713 / 1,663 | 1,085 / 1,018 |

### Runs

| Run | Heap | Wall (s): import, analysis, decompile | CPU (s) | Peak memory | Functions: text / failed / timed out | Load at start |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| OpenTTD fd-2 | - | 7.836 | 30.891 | 1054 MB (341 MB anonymous) | - | 3.50 2.63 1.59 |
| OpenTTD ghidra-4 | 3 GB | 1636.7: 22.7, 583.5, 1030.2 | 2348.0 | 5.23 GB | 44,851 / 0 / 6 | 1.18 1.88 2.00 |
| GZDoom fd-1 | - | 3.466 | 14.284 | 400 MB (220 MB anonymous) | - | 3.86 2.71 1.62 |
| GZDoom fd-2 | - | 3.815 | 15.29 | 423 MB (224 MB anonymous) | - | 4.15 5.71 5.83 |
| GZDoom fd-3 | - | 3.768 | 14.699 | 387 MB (214 MB anonymous) | - | 4.90 5.82 5.87 |
| GZDoom ghidra-1 | - | 488.53 (stopped: exit 1) | 1091.532 | 7.43 GB | - | 3.99 2.65 1.57 |
| GZDoom ghidra-2 | 4 GB | 1352.5: 17.7, 500.6, 833.9 | 1838.2 | 6.68 GB | 17,340 / 1 / 6 | 5.16 5.14 3.58 |
| OpenRCT2 fd-1 | - | 4.74 | 22.311 | 450 MB (181 MB anonymous) | - | 4.19 2.80 1.66 |
| OpenRCT2 fd-2 | - | 5.295 | 23.297 | 465 MB (186 MB anonymous) | - | 4.46 5.75 5.85 |
| OpenRCT2 fd-3 | - | 6.018 | 22.707 | 469 MB (190 MB anonymous) | - | 5.31 5.89 5.89 |
| OpenRCT2 ghidra-1 | 3 GB | 1992.1: 18.2, 796.8, 1176.6 | 2575.1 | 4.46 GB | 21,893 / 2 / 2 | 4.04 4.09 2.82 |
| OpenRCT2 ghidra-2 | 4 GB | 1811.8: 19.6, 734.5, 1057.2 | 2497.9 | 4.98 GB | 21,880 / 2 / 2 | 3.60 5.73 5.81 |

**Starts that are no PDB function, classified by hand** (the seeded sample of
`msvc-examples.json`, `objdump` around each):

| Input | Tool | Sample | What they are |
| --- | --- | --- | --- |
| OpenTTD | fast-decomp (45) | 12 | all real code inside a PDB function: 4 lone `ret`s found by the gap scan (two the `ret` of a function whose first part is in no fast-decomp function: `png_do_read_intrapixel` at 0x1409972b0 is lost, its `ret` 0x140997302 and its rest 0x140997303 are two functions; one after `int 0x29`, the fast-fail that does not return, in `__castguard_check_failure_fastfail`), 4 late starts after the `66 90` hot-patch prefix (`Vehicle::GetLastEnginePart` +2), 3 pieces of a function that have their own unwind record (`lzma_code` +0x286, `ScriptDebugWindow::SetStringParameters` +0x9f, after a tail jump), 1 `ret` after a `jmp [rax]` |
| | Ghidra (1) | 1 | real code inside `std::_LStrcoll<unsigned short>` (+0x1a) |
| GZDoom | fast-decomp (1,032) | 12 | all real function starts (prologue after `int3` padding) in third-party objects compiled without debug information (`glslang`, `libjpeg`, `lzma`): code the PDB has no function record for (section 1) |
| | Ghidra (418) | 12 | the same kind: starts in `glslang`, `libjpeg`, `zlib` objects without records |
| OpenRCT2 | fast-decomp (30) | 12 | all real code inside a PDB function: 4 shared tails (`add rsp,0x28; ret` of `HIDAPI_UpdateDevices`, `strcpy` +3 inside `strcat`'s shared copy loop), 4 lone `ret`s found by the gap scan (after a loop's last jump in `png_read_filter_row_*`, after `int 0x29` in `_ReportUnobservedException`), 3 pieces of `_Reallocation_guard2`'s destructor after a jump, 1 piece with its own unwind record (`UnDecorator::getBasicDataType` +0x78d) |
| | Ghidra (0) | | |

**Virtual calls through a named slot, checked by hand** (`scripts/bench/vcall_check.py NAME`, 30
sites per input in the program's own code, seed `msvc-vcalls`; fast-decomp only: Ghidra prints no
call through a named slot). For each: the receiver's class as the text types it, the slot, the
function the class's table holds there in the image (named by the PDB), and the source line of
the call instruction. **Is it the method the source calls?** OpenTTD 30 of 30, GZDoom 30 of 30,
OpenRCT2 30 of 30 (one of them, in `Context::LoadParkFromStream`, through an inlined callee:
judged from the callee's source). The receiver's class is the source's declared type or the
object's exact type (a `new` just before) in 29, 25 and 17 of the 30; in the others the text names a
class *derived* from the declared one (OpenTTD: `UpdateOrderDest`'s `Vehicle *v` typed `Aircraft`;
GZDoom: `IVertexMap` as `FVertexMapSimple`, `FileReaderInterface` as `StdFileReader`, `FTexture`
as `FImageTexture`, `FxExpression` as `FxOutVarDereference` and `FxIntCast`; OpenRCT2: 13
interfaces with one implementation in the program, `IStream` as `MemoryStream`, `IIniWriter` as
`IniWriter`, `IUdpSocket` as `UdpSocket`, ...): the slot, hence the method, is the same, the class
is narrower than the source says. Only 3 of the 30 sites of each input print a method name in the
slot (`vf0_deleting_dtor`); the others print the class and the slot number (`this->vt->vf7(this)`):
without a PDB, RTTI names classes, not methods.

### Who is ahead, measure by measure

1. **Functions**: fast-decomp prints 99.7 to 99.9 % of the PDB's own functions, Ghidra 48 %
   (OpenTTD), 77 % (GZDoom) and 59 % (OpenRCT2): Ghidra makes no function of most code reached only
   through pointers and vtables (as on the ELF inputs of BENCHMARK.md). Ghidra makes fewer starts
   that are no function (1 and 0 against 45 and 30 inside functions on OpenTTD and OpenRCT2); on
   GZDoom both find real functions that have no PDB record.
2. **Signatures**: on parameter positions fast-decomp is ahead on OpenTTD (19,194 exact against
   18,418) and behind on GZDoom (7,642 / 7,748) and OpenRCT2 (7,752 / 8,240), where it prints too
   many (variadic functions, below); on void or value Ghidra is far ahead on all three (it prints a
   value for a `void` function 19 to 29 times, fast-decomp 1,300 to 4,269 times). fast-decomp types
   `this` with the right class in 2,695 / 1,514 / 2,058 methods, Ghidra in none.
3. **Call sites**: fast-decomp prints the prototype's count at 97 % / 89 % / 92 % of the sites,
   Ghidra at 81 % / 89 % / 91 %; fast-decomp's misses are mostly too many (variadic callees and what
   follows from them), Ghidra's mostly too few (arguments it does not see).
4. **Classes**: both find every class with a vftable from the RTTI and name it right (after
   normalising the spelling), with the same slot counts within 1 to 2 %; fast-decomp attributes
   4,769 / 2,101 / 1,859 own member functions to their right class, Ghidra none (its class functions are
   Function ID's runtime functions), and prints 955 / 1,127 / 611 virtual calls through a named class
   (Ghidra 0); the method at a named slot was the one the source calls in 90 of 90 hand-checked sites.
5. **Fields**: Ghidra creates few structures (on GZDoom and OpenRCT2, 92 and 137 named after a
   program type have fields, mostly runtime and RTTI types) and they are nearly all exact (585 of
   658, 726 of 814 fields); fast-decomp prints far more fields (16,000 to 18,000 in class layouts per
   input, 9,800 to 13,300 in recovered structures paired with a type), 50 to 75 % exact, and 6 to 21 %
   at no member of the class, most of those beyond the class's size (item 11 of the list below).
6. **Library code**: fast-decomp names no runtime function by its bytes (confirmed: its runtime
   names all come from vtables, `std::exception::vf1`); Ghidra's Function ID names 785 / 1,297 / 191
   runtime functions (crt and cxx), 93 / 97 / 90 % of the names right, best on the VS 2019 toolset
   (GZDoom), and gives Function ID names to 17 / 6 / 22 own functions, 14 / 3 / 13 of them right.
7. **Text counters**: on the own functions both printed fast-decomp's text has 5 % / 3 % / 7 % more
   tokens and 29 % / 5 % / 12 % more casts; as many lines on OpenTTD, 4 % fewer on GZDoom, 11 % more
   on OpenRCT2; more `goto`s on OpenTTD and GZDoom (9,335 / 8,220, 11,874 / 9,097), fewer on OpenRCT2
   (26,856 / 28,211), and more functions without one on OpenTTD and OpenRCT2.
8. **Speed**: fast-decomp's export takes 3.5 s (GZDoom) and 4.7 s (OpenRCT2), the minimum of three
   runs, against Ghidra's 22.5 and 30.2 minutes to every text on one decompiler thread (its only
   finished runs on GZDoom, and the faster of two on OpenRCT2; both beside other work): 390 and 380
   times less; peak memory 0.4 to 0.5 GB (0.2 GB anonymous) against 6.7 and 4.5 to 5.0 GB. On OpenTTD
   (BENCHMARK.md's Ghidra run) 7.8 s against 27 minutes.

### fast-decomp's weaknesses on these inputs, ranked

Ordered by the number of the program's own functions each affects, summed over the three inputs
(OpenTTD / GZDoom / OpenRCT2 in each count). Reproducers are addresses in
`$FD_CORPUS/msvc/<input>/`; the examples file of each input lists more.

1. **Classes: methods attributed to no class** (classes and virtual calls). Own member functions
   (static ones included) printed without a class: 20,923 / 4,269 / 4,088 of 25,821 / 6,403 / 5,961 (Ghidra 25,809 / 6,400 / 5,948); right class 4,769 / 2,101 / 1,859, Ghidra 0.
   The class model knows only classes with a vtable (RTTI) and the methods it reaches from them
   (slots, constructors, destructors); a non-virtual method of any class keeps `sub_…`. A limit
   rather than a defect, and the largest gap to the PDB. Reproducers: `Pool<CargoPayment,…>::FindFirstFree`
   (OpenTTD 0x1406379f0), `DBot::WhatToGet` (GZDoom 0x14017c880),
   `OpenRCT2::Ride::changeStatusCreateVehicles` (OpenRCT2 0x14015b420), all printed `sub_…`.
2. **Signatures: `this` not typed** (fields and types). Of the own non-static methods printed, the
   first parameter has no class type in 13,879 / 3,695 / 1,789 (Ghidra 10,290 / 5,625 / 4,006 of
   its fewer printed methods: all but 17 / 36 / 13); the same cause as 1.
3. **Signatures: a value printed for a `void` function**: 4,269 / 1,300 / 2,234 of 21,883 / 9,377 /
   9,191 own functions of the source compared (and 1,451 / 1,305 / 407 compiler-made ones; Ghidra 19
   / 19 / 29 and 1 / 0 / 0). Mostly a result marked likely and "forwarded from a callee" (3,632 / 888 /
   728): the function ends in a call or tail call and its own callers leave `rax` unread, so the
   callee's `rax` stays printed as a result; the rest a likely result where a caller reads `rax`
   for another reason. Reproducers: `ScriptAccounting::ResetCosts` (OpenTTD 0x1400e48d0, printed
   `struct s_140174140_16 *sub_1400e48d0(void)`), `FInputDevice::~FInputDevice` (GZDoom 0x14001b4c0,
   `uint64_t FInputDevice__dtor(...)`), `OpenRCT2::Context::Quit` (OpenRCT2 0x140034fa0, `uint64_t
   OpenRCT2__Context__vf31(void)`).
4. **Virtual calls: the slot's method is a number, and most sites have no class** (classes and
   virtual calls). In own code 3,247 / 2,699 / 13,237 virtual call sites print `VCALL(p, k)` (class
   unknown) against 955 / 1,127 / 611 through a class; own functions named only by a slot number
   (`Window::vf12`): 3,105 / 1,680 / 1,709; of the 90 hand-checked named sites, 9 print a method name
   (a deleting destructor). Without a PDB the RTTI names classes, not methods, and the receiver's
   class is known only when it flows from `this`, a constructor or a stored vtable. Reproducers:
   `QueryWindow::OnKeyPress` (OpenTTD 0x1406f6c20: `this->vt->vf7(this)` for `this->Close()`),
   `DThinker::CallPostBeginPlay` (GZDoom 0x140289b70: `this->vt->vf7(this)` for `PostBeginPlay()`),
   OpenRCT2 0x140041f40 (`VCALL(v1, 4)(v1, ...)`).
5. **Call sites: too many arguments, from variadic functions** (call sites; signatures). The PDB has
   6 / 41 / 22 variadic own functions; fast-decomp prints `...` for 0 / 1 / 0 (Ghidra 0 / 0 / 0) and
   declares the four argument registers instead: MSVC's variadic prologue stores `rcx`, `rdx`, `r8`,
   `r9` into their home slots and takes the address of the slot after the last fixed one as the
   `va_list` (`lea r8,[r11+0x10]`), and the analysis reads that as four parameters, "proven". The
   extra parameters then spread: a function that calls a variadic one without setting `r8`/`r9`
   (a logging or error call) passes its own entry `r8`/`r9` on, so they become its parameters too,
   and its callers print them. Own functions with a call printing too many arguments: 143 / 2,054 /
   1,581 (Ghidra 4,124 / 230 / 399, on OpenTTD almost all `_invalid_parameter_noinfo_noreturn` with
   two leftover registers); `__noarg` 1,929 / 15,676 / 9,639 times in the own texts. Own parameter
   lists with more positions than the prototype: 132 / 871 / 708 (Ghidra 346 / 106 / 127). Reproducers: `Printf` (GZDoom 0x1403c1a50, `int32_t sub_1403c1a50(void *a1, uint64_t
   a2, uint64_t a3, uint64_t a4)` "parameters proven"), `NullParam` (GZDoom 0x14043d2f0: 870 sites in
   837 own functions print `sub_14043d2f0("\"self\"", __noarg, __noarg, a4)` for one argument; it calls
   the variadic `ThrowAbortException`), `OpenRCT2::MapGetFirstElementAt` (OpenRCT2 0x140186370, calls
   `DiagnosticLog`; 288 sites in 238 own functions print four arguments for one).
6. **Call sites: too few arguments** (call sites). Own functions with a call that prints fewer
   arguments than the callee has positions: 1,455 / 559 / 639 (Ghidra 5,394 / 2,732 / 2,841). The
   causes found, by the callees with most sites: (a) an argument the caller passes on from its own
   entry register to a callee whose parameter is only likely is dropped, at the call and in the
   caller's signature: `GetString(StringID)` (OpenTTD 0x1408e4060, `signature: ... i32 a1@rdx
   (likely)`) printed with one argument at 166 sites in 111 own functions, `sub_1408e4060(&local_30)`
   in 0x140173e30; (b) a parameter that only reaches an indirect call (the benchmark's defect 2, still
   open where the callee's own caller does not set it): `GetTileTrackStatus` (OpenTTD 0x1406e5150,
   four positions, printed with one at 64 sites), `asmjit::CodeEmitter::emit` (GZDoom 0x14059c520,
   203 sites in 104 own functions with one of four); (c) Control Flow Guard's dispatch, item 9; (d) a
   floating-point position: `ColorDistanceARGB::dist(unsigned, unsigned, double)` (GZDoom
   0x1400f5f60) printed `sub_1400f5f60(0, 0)` at 308 sites in 9 functions; (e) declared parameters the
   code does not read (`WinMain`), where both tools print fewer.
7. **Signatures: `void` printed for a value**: 869 / 357 / 560 (Ghidra 809 / 200 / 51).
   Reproducers: `TArray<FString>::Push` (GZDoom 0x14001aaf0, `void sub_14001aaf0(...)` for an
   `unsigned int`), `OpenRCT2::String::appendFormat` (OpenRCT2 0x14002b6e0, returns `char*`),
   `nlohmann::...::concat<std::string,...>` (OpenTTD 0x1400e8170, returns its string through the
   hidden pointer).
8. **Signatures: parameter positions where Ghidra's are right and fast-decomp's are not**: 163 /
   713 / 699 own functions (the opposite: 939 / 607 / 211), mostly the variadic spread of item 5 and
   item 6 (a), (b). Reproducers: `sprintf_s` (OpenRCT2 0x1400302e0), `OpenRCT2::Console::WriteLine`
   (0x140031f90), `cvarfunc_vid_gpuswitch` (GZDoom 0x14001b3b0, four for one).
9. **Wrong text: a call through Control Flow Guard's dispatch loses its target** (wrong text or
    failed check). `mov rdx,[__guard_dispatch_icall_fptr]; call rdx` with the target in `rax` prints
    as a call of the dispatch stub with the stub as its argument, `sub_140a9a940(v1, sub_140a9a940)`
    in `` `eh vector destructor iterator' `` (OpenTTD 0x140a137c4; also 0x140a1374c and 0x140a13e74):
    the destructor called (`r9`) is in no statement and the parameter is gone, so the 443 / 151 calls
    of the iterator in 389 / 118 own functions of OpenTTD and GZDoom print three arguments for four
    (GZDoom's constructor iterator, 0x1405c5660, the same; OpenRCT2's iterators make no such call).
    The rule that shows calls of the stub as calls through `rax` covers direct calls of it only.
10. **Classes: a function put in the wrong class or in a class it does not belong to**: own free
   functions put in a class 8 / 95 / 18; a method put in a base class of its class 121 / 29 / 12 (the
   destructor of a class whose own destructor only calls its base's, `ScriptObject::~ScriptObject`
   OpenTTD 0x1400e47d0 as `SimpleCountedObject`, `AirportTileTableIterator::~AirportTileTableIterator`
   0x14010e4f0 as `TileIterator`); in an unrelated class 8 / 4 / 2 (Ghidra, whose class functions are Function ID's: 12 / 3 / 13 in a wrong class). `this` typed with a base class
   334 / 101 / 11, another class 48 / 64 / 14. Most of the free functions come from a table read past its end (item 14): `iCopyColors<…>` in `FMaterial` (GZDoom 0x140364e00), `SearchNearbyHouseClass` in `HouseResolverObject` (OpenTTD 0x1407827c0).
11. **Fields: a base class's layout holds its derived classes' fields** (fields and types). Of the
    fields printed in class layouts, 1,092 / 3,681 / 1,464 of 17,934 / 17,598 / 16,106 lie at no member of the PDB class, 605 / 3,246 / 615
    of them beyond the class's size: fields that methods of derived classes access through a `this`
    typed with the base (the risk CLASSES.md section 13 names). `SimpleCountedObject` (OpenTTD, 16
    bytes) prints 47 fields, 45 of them beyond its size; `swrenderer::SWPalDrawers` (GZDoom) 23, 22
    beyond; and recovered structures passed where the PDB has one type merge several:
    1,528 / 2,090 / 2,378 of 13,252 / 9,835 / 11,222 of their fields lie at no member of the type, 1,370 / 2,000 / 2,189 beyond its size
    (OpenTTD `s_1400e51a0_1` as `std::string`: 20 of 28). 
12. **Functions lost** (functions lost). Own PDB functions without text at their address: 88 / 45 /
    24 (std 100 / 23 / 47, third-party 10 / 38 / 34, runtime 15 / 17 / 36; Ghidra misses 29,768 /
    3,716 / 7,947 own). Kinds seen: a leaf reached only by a tail jump printed inside the jumping
    function (`GroundVehicle<RoadVehicle,1>::DoUpdateSpeed`, OpenTTD 0x140694be0, inside
    `RoadVehicle::UpdateSpeed`); a hot-patchable function whose `66 90` first instruction makes the
    gap scan start 2 bytes late (`Vehicle::GetLastEnginePart`, OpenTTD 0x1405ae0c0, printed at
    0x1405ae0c2 without its name); a leaf the gap scan cuts at its first `ret`, whose first part is in
    no function at all (`png_do_read_intrapixel`, OpenTTD 0x1409972b0: bytes 0x1409972b0-0x140997301
    are printed nowhere, the `ret` and the rest are two functions).
13. **Functions: starts that are no function** (functions lost). 45 / 0 / 30 starts inside PDB
    functions (GZDoom's 1,032 are real functions without PDB records): lone `ret`s after a fast-fail
    `int 0x29` or a loop (OpenTTD 0x140a14244, OpenRCT2 0x1409cf594), pieces with their own unwind
    record (OpenTTD 0x1409c5986 in `lzma_code`), shared epilogues (OpenRCT2 0x140a55968). Each prints
    a fragment as a function.
14. **Classes: a vtable read past its end** (classes and virtual calls). Slot counts above the
    PDB's: 1 / 16 / 2 classes; 14 of GZDoom's 16 are the classes where Ghidra counts the same and the
    PDB's vtable shape is lower (the truth's limit, not counted against either), the others are real:
    `FMaterial` (GZDoom 0x14068f6d0: 122 slots for 2, the table runs into the static array of
    function pointers that follows it, whose functions then become `FMaterial::vfN`),
    `HouseResolverObject` (OpenTTD 0x140ba10e0: 8 for 5), `Concurrency::details::ThreadProxy` (GZDoom
    0x140710528: 7 for 6).
15. **Wrong text or failed check: `verify` fails** on one function of these inputs,
    `BrotliBuildCodeLengthsHuffmanTable` (OpenRCT2 0x140b74450, third-party): `verify(stack): ...
    stores of different values or widths` (reproduced in this session with `decompile --address
    0x140b74450 --verify`); likely-withdrawn texts (complete but noisier): 17 / 191 / 40 functions.
16. **Library code: no runtime function is named** (library code). Of 5,972 / 2,208 / 1,479 crt
    and cxx functions fast-decomp names 339 / 250 / 39, every one from a vtable (`std::exception::vf1`,
    `std::bad_alloc::bad_alloc`), none by its bytes; Ghidra's Function ID names 785 / 1,297 / 191 of
    them, 733 / 1,253 / 171 right. The library-recognition package's baseline. No own function is
    affected; the runtime's functions are 6.5 / 5.9 / 3.1 % of the code.
17. **Readability counters** (readability; every own function printed is concerned). On the own
    functions both printed: 5 / 3 / 7 % more C tokens than Ghidra, 29 / 5 / 12 % more casts, more `goto`s on OpenTTD and GZDoom (9,335 / 8,220
    and 11,874 / 9,097), 11 % more lines on OpenRCT2; `/* likely */` 8,936 / 7,313 / 18,379 times,
    `__clobbered_*` 1,352 / 3,472 / 4,749, `__unset` 406 / 615 / 2,545.

### What Ghidra does better here

1. **void or value**: right for 96 / 98 / 99 % of the own functions compared (fast-decomp 77 / 82 /
   70 %).
2. **Parameter positions on the new inputs**: 7,748 and 8,240 exact against 7,642 and 7,752, and far
   fewer call sites with too many arguments on them (720 and 586 against 6,028 and 7,881): it does
   not take a variadic function's spilled registers for parameters.
3. **Runtime functions named by Function ID**: 785 / 1,297 / 191 crt and cxx functions named, 93 /
   97 / 90 % of them right (best with its VS 2019 database, GZDoom's toolset); a few own functions
   misnamed (Function ID names 17 / 6 / 22 own functions, 14 / 3 / 13 of them right).
4. **Shorter text**: fewer tokens and casts on every input, fewer `goto`s on OpenTTD and GZDoom,
   fewer lines on OpenRCT2; its few structures (on the new inputs) are nearly all exact.
5. **No fragments as functions** (1 / 0 / 0 starts inside functions where fast-decomp has 45 / 0 / 30).

### Material for independent reviews

`scripts/review_sample.py` generalises the sampling of [BENCHMARK.md's
reviews](BENCHMARK.md#independent-reviews) to both kinds of ground truth (ELF with a symbol table
and C source; PE with a PDB and C++ source through the line records). It draws, by the order of
SHA-256(`fd-review-msvc:<name>@<address>`), functions of the program's own code (`own`, not a
standard-library name, not compiler-made, not folded) that both tools printed, whose definition in
the checkout (from the nearest line naming the function at or above the first line record to the
brace that closes it) has 15 to 120 lines; each tool is decompiler A in half of them (alternately,
in the order of a second hash). Each file holds a first line with the object's compiler and options
(from the PDB's compile records) and the Windows x64 argument registers, the source, for a method
its class's declaration from the checkout's headers (up to 160 lines), the two texts from their
declarations (no tool's comment header) and `objdump -d -M intel` of the function's range; the
script refuses to write a file that names a tool. The key is a separate file. Made with:

<!-- skip: hours of Ghidra runs and the corpus's MSVC inputs; the commands of this measurement -->
```sh
python3 scripts/review_sample.py openttd 30 --dir REVIEW/openttd --key KEY/openttd.tsv \
    --min-methods 20 --min-vcalls 10 --fd-run fd-2 --ghidra-run ghidra-4
python3 scripts/review_sample.py gzdoom 15 --dir REVIEW/gzdoom --key KEY/gzdoom.tsv --ghidra-run ghidra-2
python3 scripts/review_sample.py openrct2 15 --dir REVIEW/openrct2 --key KEY/openrct2.tsv --ghidra-run ghidra-1
```

OpenTTD: 30 functions, 20 methods, 10 with a virtual call (by the machine code: a call through a
slot of a table loaded from an object's first word); GZDoom: 15 (9 methods, 3 with a virtual call);
OpenRCT2: 15 (4 methods, 6). fast-decomp is A in 15, 8 and 8 of them. The person who measured did
not read them for errors.

### Caveats

- **A development input.** fast-decomp was developed while reading OpenTTD's output; GZDoom and
  OpenRCT2 are new to it. Its numbers on OpenTTD are better than on the other two in most measures
  (parameters, call sites, fields).
- **The truth is the source's**, not the machine code's: a parameter the code never reads is a
  position both tools print fewer of; a prototype says `void` where the code leaves a value in
  `rax`. Both tools are measured against the same prototype.
- **Ghidra's runs.** One decompiler thread (the most that fit the 8 GB cap on OpenTTD); a 4 GB heap
  on GZDoom where 3 GB ran out; the times of the two new inputs were taken with other agents'
  builds beside them (load 3.6 to 5.8 at the start), and GZDoom's measured run ran at the same time
  as OpenRCT2's first: the times are an upper bound for Ghidra. A third GZDoom run, started alone,
  was stopped by hand after 30 minutes when the machine's load reached 12 to 20 (`ghidra-3`,
  `STOPPED.txt`).
- **Names**: class names are compared after removing white space, underscores, keywords and the
  quoted scope of local classes, so two lambdas of different functions with the same shape compare
  equal; Ghidra's Function ID names are compared by their last component.
- **Fields**: only layouts that fast-decomp prints under a PDB class's name, and recovered
  structures reached through a parameter of a function whose printed count equals the prototype's;
  a base at a non-zero offset (multiple inheritance) is not followed in fast-decomp's layouts.
- **Virtual calls**: the hand check covers the method; the receiver's class it reports is the
  class the text names, not checked for every site against the object's dynamic type.
- Not measured: wrong statements in the texts (that is the reviewers' work, below); runtime
  functions by Function ID on OpenTTD's toolset beyond what Ghidra's databases (VS 2019 at the
  newest) cover.

### Reproduce

<!-- skip: hours of Ghidra runs and the corpus's MSVC inputs; the commands of this measurement -->
```sh
cargo build --release -p fd-cli
export FD_CORPUS=/path/to/corpus FDBENCH_OUT=/path/to/results
export GHIDRA_INSTALL_DIR=/path/to/ghidra_12.2_PUBLIC JAVA_HOME=/path/to/jdk-25
export FDBENCH_WRAP_GHIDRA="tools/heavy -m 8G" FDBENCH_WRAP_FD="tools/heavy -m 6G"   # or the systemd-run default
R="python3 scripts/bench/run.py"
$R prepare gzdoom openrct2
for n in gzdoom openrct2; do $R fd-bench $n; for k in 1 2 3; do $R fd $n --run $k; done; done
$R --heap 4G ghidra gzdoom --run 2 --threads 1 --sample-first   # run 1: --heap 3G (out of heap)
$R --heap 3G ghidra openrct2 --run 1 --threads 1 --sample-first
$R --heap 4G ghidra openrct2 --run 2 --threads 1 --sample-first
$R fd openttd --run 2                                           # OpenTTD's Ghidra run: BENCHMARK.md's ghidra-4
python3 scripts/bench/msvc_measure.py openttd --fd-run fd-2 --ghidra-run ghidra-4
python3 scripts/bench/msvc_measure.py gzdoom --ghidra-run ghidra-2
python3 scripts/bench/msvc_measure.py openrct2 --ghidra-run ghidra-1
python3 scripts/bench/msvc_report.py --json docs/msvc-measure-results.json   # these tables
python3 scripts/bench/vcall_check.py openttd --fd-run fd-2                    # the 30 sites of each
python3 scripts/bench/vcall_check.py gzdoom; python3 scripts/bench/vcall_check.py openrct2
```

`msvc_measure.py` writes `msvc-measure.json`, `msvc-examples.json` (the reproducers: per kind of
miss, addresses and texts, call-site misses by callee with their sites and own callers) and
`msvc-functions.tsv` (every PDB function with each tool's declaration) under `$FDBENCH_OUT/NAME/`;
about 2 minutes and 2 GB on OpenTTD.

## 8. Independent reviews of C++ functions, and what changed after section 7

**Method** (the one of [BENCHMARK.md](BENCHMARK.md#independent-reviews)): a separate model
instance per review is given, for each function, the source (and the class declaration for a
method), the texts of the two tools under the labels A and B (the assignment changes per function,
each tool is A in half), and the machine code. It is not told which tools they are or which one
anyone favours; it can recognise the two styles, so the review is not blind. It lists, against
the machine code, every statement that contradicts what the function does, and says which text
it would rather work from. Functions are drawn by seed with `scripts/review_sample.py` among the
program's own functions of 15 to 120 source lines that both tools printed (the "Material for
independent reviews" paragraph of section 7); neither tool is given the PDB.

**First round** (fast-decomp at `b1727a5`): 60 functions, 30 of OpenTTD, 15 of GZDoom, 15 of
OpenRCT2. **Second round** (fast-decomp after the fixes to signatures and call lists): the 28 of
those 60 whose fast-decomp text had changed were reviewed again by new reviewers, the other 32
keep their first verdict; and 30 fresh functions, 10 per game, drawn with another seed.

| | fast-decomp's text preferred (clearly) | Ghidra's preferred (clearly) | neither | texts with a wrong statement: fast-decomp / Ghidra |
| --- | ---: | ---: | ---: | --- |
| The 60, first round | 39 (20) | 15 (4) | 6 | 21 / 39 |
| The same 60, second round | 47 | 8 | 5 | 6 / 39 |
| 30 fresh functions, second round | 16 (9) | 10 (1) | 4 | 5 / 12 |

Per game in the first round: OpenTTD 23 / 4 / 3 with wrong statements in 7 against 21 texts,
GZDoom 9 / 5 / 1 (5 against 8), OpenRCT2 7 / 6 / 2 (9 against 10); in the second round of the
same functions: 25 / 2 / 3, 11 / 3 / 1 and 11 / 3 / 1. Ghidra's count in the second row is the
first round's: its texts did not change and were not counted again as a whole.

**What was wrong in fast-decomp's texts in the first round**, almost all in how results,
parameters and calls are printed: an output invented on a call for a register the callee
preserves; a value returned by a `void` function, or `void` for a function returning its hidden
result pointer; a variadic function read as four fixed parameters, which spread to its callers;
parameters and arguments lost where a value only reaches an indirect call; a tail call's stack
arguments printed as unset. **What was still wrong in the second round** (6 of the 60, 5 of the
30): stack arguments of ordinary calls left out of the call or printed as unset, a placeholder
where the caller sets the argument, a virtual call that loses a forwarded argument, a data table
printed as a string literal, one function named after a helper inlined into it, one variable
typed with one of three sibling classes, and two results. Most of these were fixed after that
round (`__unset(` 746 / 901 / 7,391 → 22 / 122 / 46; tables read as tables; a string-derived name
on MSVC code needs two calls; a variable of several classes takes their common base); the
current text has not been reviewed again.

**Why reviewers preferred fast-decomp's text**: complete argument lists (Ghidra's texts drop
arguments often, `this` on virtual calls among them), the class and method named, virtual calls
shown as slot calls, typed fields. **Why they preferred Ghidra's** where both were right: shorter
text, variables that keep one meaning, `else if` chains, real `switch` case values, demangled
lambda and RTTI names.

**Measures taken again after the fixes** (same scripts, own functions both tools print, OpenTTD /
GZDoom / OpenRCT2; measured on the branches that made the changes, on a machine shared with other
jobs):

| | Section 7 (`b1727a5`) | After |
| --- | --- | --- |
| void or value right | 76.5 / 82.4 / 69.6 % | 94.5 / 91.8 / 96.4 % (Ghidra: 96 / 98 / 99 %) |
| call sites with the prototype's argument count | 97 / 89 / 92 % | 98.3 / 98.2 / 98.0 % (Ghidra: 81 / 89 / 91 %) |
| call sites with too few / too many arguments | 3,195 / 1,627 / 2,381 and 1,153 / 6,028 / 7,881 | 2,438 / 1,005 / 2,301 and 95 / 237 / 203 |
| own functions lost | 88 / 45 / 24 | 5 / 8 / 6 |
| runtime functions named by their code, right | 0 | 1,154 / 1,231 / 848 with the shipped signatures (201 / 484 / 604 with the program's own build left out); Ghidra: 733 / 1,253 / 171 |

**Limits.** One reviewer model per review and a different instance each time; small samples;
three programs, one of which (OpenTTD) fast-decomp was developed against; the fresh sample is
the fairer one and is closer (16 against 10) than the paired one; where the two tools disagree
about a call's unused trailing argument, reviewers did not agree on what counts as wrong.
