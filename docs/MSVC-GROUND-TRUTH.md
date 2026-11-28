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
