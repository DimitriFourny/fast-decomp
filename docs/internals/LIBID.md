# Library recognition (`fd-libid`)

Games link the C runtime and the C++ standard library statically: thousands of their functions
are library code that would otherwise print as `sub_<hex>`. `crates/fd-libid` recognises such
functions by their code, without debug information, from **signature files** built from
programs that have names, and gives them their names as a `likely` fact; `fd-pipeline` puts
those names in the name table, the headers and the prototypes of the text
([NAMES.md](NAMES.md), [PIPELINE.md](PIPELINE.md)); `fast-decomp libsig` builds, merges,
describes and measures files ([CLI.md](../reference/CLI.md#libsig-build-merge-info-match)).

```rust
let sigs = fd_libid::sig::compute(&image, &program, &|len| true);         // one Signature per function
let mut b = fd_libid::file::Builder::default();                          // a file being made
fd_libid::build::add_program(&mut b, &image, &program, &sigs, &labels);   // labels: names, library
let bytes = b.write();
let file = fd_libid::file::SigFile::parse(Cow::Owned(bytes))?;           // checked once, then no panic
let sel = fd_libid::toolset::select(&[&file.meta], &fd_libid::toolset::identify(&image));
let m = fd_libid::matcher::run(&[&file], &[true], &[&file], &program, &sigs, &known, Rules::default());
m.named(id); m.candidates(id);                                            // Named { file, entry, evidence }
```

Status: `likely`. A recognised name is a name and C types for its calls, nothing else: the function's body
is analysed as any other, whether it returns comes from its code (never from the prototype of
the name), and every check of `likely` facts applies ([validity](../guide/validity.md)).

## 1. Where it acts

After discovery, `Session::open` reads which toolset made the image (section 5), finds the
signature files that apply, signs the functions of the lengths those files have, and matches
them. A function that has no name from its symbols, exports, imports or debug information then
gets the library name, source `library`, trusted below debug information and above every
`likely` source (the order: `user`, `symbol`, `export`, `import`, `pdb`, `dwarf`, `library`,
`string`, `table`, `vtable`). The header says so:

```c
/* memset @ 0x140a9b2e0
 * name: memset (library signature, likely: MSVC 14.38 vcruntime140.dll)
 * library signature: code and calls, round 1
```

`library signature:` gives the evidence (section 6): `code`, `code and calls, round N`, or
`code; its calls not checked`. A function the files describe with several names (and no
look-alike of a program's own code) lists them when there are at most four:
` * library candidates (likely; the code of each): _Dtest, _dtest`. When `fd-libdata` declares a
C function of the name (`memset`, `strlen`, `qsort`), the header shows that prototype, and its
C types go to the type stage at every direct call of the function, as a call of the import's
would get them, but only when it agrees with the code: it is not variadic, has no stack
parameter, and its parameter registers are those of the function's own parameter list (with
the ones the list hands on unread, "at least these"): ` * library prototype (fd-libdata,
likely): void *memset(void *Dst, int Val, size_t Size); its C types go to the calls`, else `;
not used: its code reads r9 as parameters, which the prototype does not declare` (or `a stack
parameter`, `variadic`, `the prototype declares rdx, which its code does not read`). The
prototype is never the function's own: its parameters, their number and evidence, its result
and whether it returns stay what its code proves. (Applied as the function's own prototype, as
for a symbol named like a library function, it made the parameters name evidence; a function
that only hands its argument on to a recognised `free` then lost that parameter, and on
GZDoom the 1,368 calls of such an `operator delete` printed no argument: section 8.) Names of
C++ functions (decorated, `?_Xlength_error@std@@YAXPEBD@Z`) are demangled like any other and
spelled as identifiers by the name table's rules (`std___Xlength_error`).

**Which files** (in this order, all of them pooled): those named with `--libsig FILE[,FILE...]`
(`LibsigOptions::files`); the project's, `<project>/libsig/*.libsig` (the directory of
`BIN.fdproj`); the user's, `$FD_LIBSIG_PATH` (directories separated like `PATH`), else
`$XDG_DATA_HOME/fast-decomp/libsig`, else `~/.local/share/fast-decomp/libsig`; the shipped ones
(section 7). `--no-libsig` (`LibsigOptions::off`) turns recognition off: nothing is read or
computed and the text is what a build without recognition prints. An image whose debug
information was read (a PDB, DWARF) is not matched either: every function has its name. **Laziness**: the shipped
files are tagged with their family and not even read for a program of another family (an ELF,
a mingw PE: Godot pays nothing); a file is read in a few milliseconds (every check is done
then); signatures are computed only when a file applies, and only for the functions whose
length some applicable file has.

## 2. The signature

A function is the one discovery found: its blocks, in address order, overlaps once (the same
blocks the rest of the pipeline decompiles). The same
definition is used on both sides, so a file built from a program with names describes the
functions discovery finds in a stripped one. Each instruction is decoded (`iced-x86`) and its
bytes hashed after **masking**, exactly:

| Masked (zeroed) | Why |
| --- | --- |
| the displacement of every `call` | another function's address moves with the link |
| the displacement of a `jmp`/`jcc`/`loop`/`jrcxz` whose target lies outside the function's blocks | a tail call; a jump inside the function is relative to it and stays |
| every RIP-relative displacement | data, import slots and other functions move |
| every byte a base relocation (`DIR64`) covers | an absolute address |
| the `disp32` of a `[base + index*s + disp32]` operand whose value is the RVA of a section byte | MSVC's switch tables, addressed from `__ImageBase` (`mov ecx, [rdx+rax*4+0x9b2f40]`) |

Nothing else: immediates, internal jumps and the instruction encodings stay. What the masked
places point to goes into the **data context**, a second hash, in instruction order: the name
of each import called or read (an IAT slot, a thunk), the bytes of read-only data (a C string or
UTF-16 string to its terminator, else as many bytes as the instruction reads, at most 256,
relocated bytes zeroed), a mark for writable data, for code, for the image base, for a call of
a function. The functions called, jumped to or whose address is taken are listed in order: once
they have names, the hash of those names in order is the **call context**. A signature is then
(code hash, length, data context), plus the call context when known; `masked` counts the masked
bytes (`len - masked` is what the function's own bytes say, the length rules of section 6).

The hash is fixed by the format (`hash.rs`: 8-byte words through splitmix64's finalizer, the
length at the end; an independent Python implementation gives the values the tests pin).

## 3. Signature files

Little-endian, version 1 (`file.rs`): a 32-byte header (`FDLIBSIG`, version, counts), the meta
text (`family`, `toolsets`, `builds`, `component`, `linked`, one `library=NAME BUILD...` line per
library, one `origin=` line per input), the library names, the function names (offsets, then the
bytes), then 40-byte entries sorted by code hash: `code`, `data`, `calls` (u64), `len`, `name`
(u32), `library` (u16), `flags` (`OWN`: a program's own code, no name; `CALLS`: the call context
is valid). Reading checks every count, offset, string and the sort, and builds a 4,096-bucket
index on the top bits of the code hash: a lookup is one bucket probe. Files are a few hundred KB
and read in about a millisecond; nothing read can panic later (tested: every truncation and
thousands of corrupted files).

`libsig merge` combines files: equal entries (same signature and name, any library) once;
entries that give one signature several names stay, as a group that names nothing and lists
its names as candidates (dropping them would let a later merge with only one of the names name
it); own-code entries that no library entry has the code of are dropped; `--library` keeps some
libraries only. Writing is deterministic: the bytes depend only on the entries.

## 4. Building files

**From a PE and its PDB** (`libsig build FILE --pdb PDB`): the PDB's module list says which
object each function's entry came from (the code section contributions, `fd_names::pdb::modules`)
and the object's library says what it is, `scripts/msvcpe.py`'s rule
(`build::module_class`): an object from a library of the MSVC toolset or the Windows SDK is
runtime code, `crt` (`libcmt`, `libucrt`, `libvcruntime`, `msvcrt`'s static part, `oldnames`,
...) or `cxx` (`libcpmt`, `msvcprt`, `libconcrt`, `comsuppw`); import libraries and `* Linker *`
are not; any other library is third-party; the rest is the program's own. One entry per runtime
function with each name its address has (folded functions have several: they make one group);
for a function of the program's own of at most 256 bytes, an `OWN` entry (a look-alike of
library code, which then names nothing). Funclets (`$fin$`, `` `1'::dtor$ `` names, discovery's
funclets) are left out: they are named after their parent and as generic as the cleanup they
run. The file records each library's compiler builds (`S_COMPILE3`: `libcmt 19.38.33030`), the
toolset they give (compiler 19.N is toolset 14.N), and the component: `ucrt` for the Universal
CRT, whose objects the Windows SDK's compiler made (its builds follow the SDK, not the
toolset), `vc` for the toolset's own libraries; `linked` keeps the toolsets the input program
was linked with (how a program without a Rich header picks a UCRT file). The PDB must have the
image's GUID and the record's age in its information or its DBI stream (Microsoft's symbol
server raises only the first).

**From a runtime DLL and its PDB** (`--whole vcruntime140.dll`): every function is library code
of that name (the DLL's objects come from no library). Measured (section 8): a runtime DLL's
code is the static library's of the same build for most functions.

**From an image with symbols** (an ELF, a mingw PE; `--archive LIB.a ...`): the functions whose
symbol the static archives define (their `ar` symbol table, GNU or Microsoft layout) are library
code of `--library NAME`; `--all-symbols` takes every named function. Family `gnu`.

## 5. Which files apply

`toolset::identify` reads what a stripped image still says: the Rich header's tool builds (every
object's compiler build, the runtime libraries' among them: OpenTTD's lists 33030, its `libcmt`
objects' build, and 30795, its UCRT's), the linker version of the optional header; a PE with a
Rich header or a linker version 14 is family `msvc`, anything else `gnu`. Then per component
(`toolset::select`): the files one of whose library builds the Rich header lists (rule
`Builds`); else, without a Rich header (`/EMITTOOLVERSIONINFO:NO`: OBS), those whose toolset is
the linker's version, for a UCRT file those linked with it (`Version`); else every file of the
component, each matched alone, and the one that names the most functions is used (`Best`, the
first of equals in the files' order). `Builds` and `Version` files are *exact*: of the program's
own library build or toolset.

## 6. Matching and the ambiguity rules

`matcher::run`: each function (not an import thunk, not a funclet) is looked up by its code
hash; the entries of the same length and data context are its candidates. Then:

1. **Look-alikes in the program** (the same code, length and data context, several functions)
   name nothing by their code: a program has one function of a name, and the code cannot say
   which (OpenTTD has 30 identical `use_facet<…>` instances, five identical `uninitialize_
   environment`-shaped functions).
2. **Code**: a function that calls no other is named when its candidates have one name, none is
   a program's own code, it has at least 16 bytes that are not masked (48 when it refers to
   nothing that says what it is: no import, string, constant or table, `Signature::refs`), its
   name is no template instance, and no file of the family (any toolset) gives the same code
   another name or marks it as own code (`has_twin`).
3. **Calls**, in rounds: a function that calls others is named when its call context is known
   (every callee has a name: the image's, or one recognised in an earlier round) and exactly one
   name's entries have that call context; its look-alikes must all have other, known call
   contexts. Rounds repeat while they name something (at most 8).
4. **Unchecked**: when no round names more, a function whose call context cannot be known (some
   callee has no name) is named from its code when it has at least 64 bytes that are not
   masked, every candidate comes from an exact file, its name is no template instance and has no
   twin; then rounds again.
5. Anything else with candidates gets them listed (when it has 16 unmasked bytes), never a name.

Each rule comes from a wrong name it removed in the leave-one-out runs of section 8 (before
them: 217 wrong of 831 names on OpenTTD; after: 0 of 203):

| Rule | What it removed (measured) |
| --- | --- |
| look-alikes in the program | template instances identical across arguments (`use_facet<…>` ×30, `type_case_integer_parse_into_buffer<…>` ×5 on OpenTTD), funclets of one shape |
| calls before code for functions that call | wrappers whose code is the same and whose callees differ: `_wcsicmp`/`_stricmp`, `_gmtime64`/`_localtime64`, deleting destructors |
| unchecked only from exact files | a function whose code stays while its callees change between builds (`write_string` of two UCRT builds) |
| templates need their calls | `basic_streambuf<char>`/`<wchar_t>`/`<unsigned short>::_Init`, `codecvt<…>::do_length`, `basic_string<…>::_Tidy_deallocate` of other arguments: 10 of 19 remaining wrong names, at the cost of 15 % of the names |
| twins in any file | a constructor of one class named after another's of the same code; `_localtime64` named from a file that has only `_gmtime64` |
| funclets left out | `$fin$0` funclets of a lock release, identical in dozens of CRT functions |
| a table of addresses by its length; pure code needs 48 bytes | `critical_section`'s constructor (field stores, 38 bytes) named `_NonReentrantPPLLock`'s; `_RefCounter::_Destroy` (a call through the control-flow guard's pointer, 31 bytes) named `_AsyncTaskCollection::_Destroy`'s; `__ExceptionPtrSwap` (29 bytes) given to a program's `shared_ptr<Box>::swap` |

The lengths: wrong names were spread over the length buckets once the other rules applied, so
the thresholds stay low: 16 bytes not masked for code that refers to something that says what
it is (an import, a string, a constant, a table), 48 for *pure* code that refers to nothing
(field stores, a call through a pointer: generic at those lengths, three of the last wrong
names), 64 for the unchecked rule, below which its wrong names fell. The recall these cost:
OpenTTD 224 → 205 names, GZDoom 551 → 487, obs-browser-page 465 → 440 (leave one out, before
the merge of discovery's latest changes), for 2, 1 and 1 wrong names fewer.

## 7. Shipped files and their provenance

`crates/fd-libid/data/msvc/`, embedded with `include_bytes!` behind the `msvc-signatures`
feature (on by default; `cargo build --release -p fd-cli --no-default-features` builds without
them), made by `crates/fd-libid/tools/build-data.sh` from the corpus' six MSVC inputs and the
runtime DLLs `tools/fetch-dlls.py` fetches (conda-forge's `vc14_runtime` packages, the PDBs
from Microsoft's symbol server). Provenance, and what the owner must decide:
`crates/fd-libdata/NOTICE.md` and [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md).

| File | Bytes | Library entries / own-code entries / names | From |
| --- | ---: | --- | --- |
| `msvc-vc-14.29.libsig` | 520,137 | 4,102 / 476 / 3,661 | GZDoom 4.7.1's runtime objects (cl 19.29.30034); conda-forge `vc14_runtime` 14.29.30139's DLLs (whose objects are 19.29.30034 too) |
| `msvc-vc-14.38.libsig` | 666,639 | 5,145 / 1,403 / 4,666 | OpenTTD 14.1's (19.38.33030); `vc14_runtime` 14.38.33135's DLLs (19.38.33030) |
| `msvc-vc-14.44.libsig` | 510,244 | 3,937 / 367 / 3,649 | SumatraPDF 3.6.1's, OBS 33.0.3's two programs' (19.44.35207); `vc14_runtime` 14.44.35211's DLLs (19.44.35207) |
| `msvc-vc-14.50.libsig` | 461,885 | 3,573 / 573 / 3,324 | OpenRCT2 0.5.7's (19.50.35721); `vc14_runtime` 14.51.36247's DLLs (19.50.35721) |
| `msvc-ucrt-19.13.26213.libsig` | 79,681 | 822 / 198 / 818 | GZDoom's UCRT objects |
| `msvc-ucrt-19.30.30795.libsig` | 502,661 | 3,520 / 935 / 3,494 | OpenTTD's |
| `msvc-ucrt-19.38.33145.libsig` | 121,968 | 1,138 / 599 / 1,094 | OpenRCT2's, SumatraPDF's, `obs-browser-page.exe`'s |

2.86 MB in all (the executable grows by as much). The DLLs' objects were compiled by the same
build as the static libraries' of the same release (the PDBs' `S_COMPILE3` say so), which is why
a DLL file names functions of a static program at all. Not shipped: `ucrtbase.dll` (conda-forge's
`ucrt` 10.0.22621 and 10.0.26100 with their PDBs): matched alone against the static UCRTs of the
corpus it named 92-100 % right (no build in common: the toolset rule never chooses it).

## 8. Measurements

Truth: the PDB of each input (its names at each function's entry, every name of a folded
function; the class of the entry's module as in section 4), against the functions discovery
finds in the image without the PDB. `fast-decomp libsig match FILE --sig ... --only --truth PDB`
(`--wrong` lists the wrong names); the runs are `crates/fd-libid/tools/build-data.sh`'s
intermediate files. Right counts a name the truth has at the address; also (counted apart,
under 0.6 % of the names) a C name that differs only by underscores and case (`strdup` and
`_strdup`, `_Dtest` and `_dtest`: the UCRT's aliases) and, for decorated C++ names, the same
qualified name under another signature (`write_string(…, __crt_cached_ptd_host&)` for
`write_string(…, __crt_deferred_errno_cache&)`: a parameter type renamed between UCRT builds);
measured 2026-11-28 on the 6-core VM.

**Leave one out** (the input's own files left out; every other corpus file and the four DLL
files: what a new game gets). Runtime functions: right / wrong / with candidates / unnamed:

| Input | named: right / wrong | precision | crt | cxx | third-party: right / wrong | share named: functions / code |
| --- | ---: | ---: | --- | --- | --- | --- |
| OpenTTD | 203 / 0 | 100.00 % | 164 / 0 / 387 / 3,762 of 4,313 | 37 / 0 / 233 / 1,322 of 1,592 | 0 / 0 | 0.18 % / 0.48 % |
| OpenRCT2 | 606 / 1 | 99.84 % | 583 / 0 / 255 / 425 of 1,263 | 21 / 0 / 16 / 144 of 181 | 2 / 1 | 1.95 % / 1.65 % |
| GZDoom | 485 / 0 | 100.00 % | 85 / 0 / 260 / 724 of 1,069 | 399 / 0 / 200 / 485 of 1,084 | 0 / 0 | 2.33 % / 1.44 % |
| SumatraPDF | 579 / 0 | 100.00 % | 551 / 0 / 275 / 319 of 1,145 | 22 / 0 / 28 / 63 of 113 | 6 / 0 | 3.41 % / 2.71 % |
| obs64 (`/MD`) | 26 / 0 | 100.00 % | 19 / 0 / 11 / 32 of 62 | 6 / 0 / 4 / 42 of 52 | 0 / 0 | 0.25 % / 0.11 % |
| obs-browser-page | 442 / 1 | 99.77 % | 416 / 1 / 177 / 125 of 719 | 24 / 0 / 36 / 48 of 108 | 2 / 0 | 12.74 % / 17.17 % |

The wrong names: `_Query_perf_counter` for SDL's `SDL_GetPerformanceCounter_REAL` (third-party
code identical to the CRT's), `_wcsnicmp_validate_param` for `_wcsicmp_validate_param`. Recall
is what it is: OpenTTD's UCRT build (19.30.30795) and GZDoom's (19.13.26213) are in no other
input, so only code identical across builds names anything there (crt 164 and 85); where the
build is shared (SumatraPDF, OpenRCT2, obs-browser-page's UCRT 19.38.33145), half the C runtime
is named. By evidence, the six inputs together: code 500 right / 1 wrong, calls 537 / 1,
unchecked 1,304 / 0. Before the rules of section 6 the same runs gave 217 wrong names of 831 on
OpenTTD and 27 of 381 on GZDoom.

**Own build from other programs** (only the files of the input's own library builds: other
programs' and the DLLs of its toolset): OpenTTD 173 / 0, OpenRCT2 623 / 2 (99.68 %), GZDoom
458 / 1 (99.78 %), SumatraPDF 607 / 1 (99.84 %), obs64 26 / 0, obs-browser-page 460 / 1
(99.78 %). **The DLLs of the toolset alone** (what DLL-derived signatures recognise in
statically linked programs): OpenTTD 173 / 0, OpenRCT2 150 / 1, GZDoom 458 / 1, SumatraPDF 66 /
1 (98.51 %), obs64 23 / 0, obs-browser-page 60 / 1 (98.36 %): the DLL's `_Init_locks_dtor` is the
static library's `std::_Init_locks::~_Init_locks`, code another file of the build tells apart;
a DLL file alone names little of the UCRT (the DLLs are the toolset's, the UCRT is
`ucrtbase.dll`'s) and most of the C++ library where the program uses it (GZDoom's `libconcrt`).

**Beyond exact matches.** *Other toolset builds only* (the files of every other build, the
input's own build's left out: recognition across builds by code identical across them, by the
call structure among recognised functions, by the strings, constants and imports of the data
context): OpenTTD 71 / 0, OpenRCT2 40 / 1 (the SDL function), GZDoom 98 / 0, SumatraPDF 40 / 0,
obs64 11 / 0, obs-browser-page 32 / 0: 0.1 to 1 % of the functions. The leave-one-out runs above
use such files where no file of the input's build exists (the `Best` rule: GZDoom's and
OpenTTD's UCRT), without the unchecked rule. *The standard library compiled into the program's
own objects*: section 9.

**Shipped files** (every input's own runtime data included: what fast-decomp gives these six
programs), right / wrong: OpenTTD 1,161 / 0 (crt 994, cxx 160), OpenRCT2 855 / 1, GZDoom 1,234 /
0 (crt 663, cxx 568), SumatraPDF 691 / 0, obs64 61 / 0, obs-browser-page 461 / 0; of the
functions' code 2.5 %, 2.5 %, 4.8 %, 3.4 %, 0.3 %, 19.6 %.

**Against Ghidra's Function ID** (Ghidra 12.2, its `vs2019_x64` and older databases; measured by
`scripts/bench/msvc_measure.py`, MSVC-GROUND-TRUTH.md, "Library names"): of the runtime functions
(crt and cxx) Ghidra names right 733 on OpenTTD, 1,253 on GZDoom (Visual Studio 2019, the
newest toolset its databases cover) and 171 on OpenRCT2, at 93 / 97 / 90 % of the names it gives
them. fast-decomp with the shipped files: 1,154 / 1,231 / 848 right, no wrong runtime name;
left out the input's own files (what a new game gets): 201 / 484 / 604 right, no wrong runtime
name. On GZDoom Ghidra's database has the program's library build and fast-decomp's
leave-one-out has only the DLLs' and other builds' files: its C runtime, whose UCRT build no
other input has, is where the difference is (85 against 675 crt functions right).

**Effect on the text.** Call sites against the PDB's prototypes (every direct call printed
whose callee has a PDB prototype, not variadic, not folded; exact / too few / too many
arguments; string literals left out), each input exported without its PDB, recognition off
(`--no-libsig`) and on (`measure6.py` of the scratch measurements, on `scripts/bench/
msvc_measure.py`'s definitions). Before the fix of section 1 (the prototype as the function's
own) and after it:

| Input | off: all calls | on, before | on, after | calls of recognised functions: off / on before / on after |
| --- | --- | --- | --- | --- |
| OpenTTD | 179,301 / 3,116 / 1,365 | 179,293 / 3,123 / 1,366 | = off | 20,972 / 243 / 23; 21,008 / 207 / 23; = off |
| OpenRCT2 | 119,562 / 2,532 / 8,073 | 119,373 / 2,717 / 8,077 | = off | 7,941 / 195 / 92; 7,789 / 346 / 93; = off |
| GZDoom | 70,118 / 1,466 / 6,112 | 67,603 / 3,981 / 6,112 | = off | 8,308 / 246 / 128; 8,344 / 210 / 128; = off |
| SumatraPDF | 62,252 / 2,185 / 7,361 | 62,856 / 1,581 / 7,361 | = off | 6,418 / 700 / 6; 7,046 / 72 / 6; = off |
| obs64 | 27,690 / 2,871 / 7,134 | = off | = off | 521 / 30 / 0, all three |
| obs-browser-page | 10,092 / 266 / 90 | 10,213 / 145 / 90 | = off | 1,659 / 159 / 5; 1,781 / 37 / 5; = off |

Recognition now changes no call's argument count on any input. Before, GZDoom lost 2,515 exact
calls (1,368 of them the `operator delete` thunk to `free`, whose argument had become name
evidence), OpenRCT2 185 and OpenTTD 7, while SumatraPDF and obs-browser-page gained 604 and 121
(a prototype that completed an "at least these" list: a gain that would need the interface
stage to take a prototype only where it adds to what the code proves, not done here). The
prototypes against the PDB's (the recognised functions with an `fd-libdata` prototype):

| Input | used: agrees with the PDB / differs / no PDB prototype | not used (agrees / differs) | not used because |
| --- | --- | --- | --- |
| OpenTTD | 189 / 0 / 16 | 20 / 0 | a stack parameter 18, the code reads r8 1, declares rcx unread 1 |
| OpenRCT2 | 149 / 0 / 24 | 23 / 0 | a stack parameter 17, the code reads rdx 3, r9 2, r8 1 |
| GZDoom | 150 / 0 / 19 | 18 / 1 | a stack parameter 14, the code reads r8 3, variadic 1, stack arguments 1 |
| SumatraPDF | 134 / 0 / 20 | 12 / 2 | a stack parameter 12, variadic 2 |
| obs64 | 2 / 0 / 0 | – | – |
| obs-browser-page | 68 / 0 / 6 | 6 / 0 | a stack parameter 6 |

("Agrees": the same number of argument positions; `_clearfp`, which the PDB records as
`(...)`, a C function defined without a prototype, counts as its `(void)`. "No PDB prototype":
assembly objects, `memset`, `memcpy`, whose procedure records have none.) No used prototype
disagrees with the PDB, so no name is refused a prototype beyond the rule.

OpenTTD 14.1 (`big/openttd-msvc.exe`, no PDB, the shipped files): 1,161 functions named, 225 of
them with an `fd-libdata` prototype; 1,808 functions get a `library candidates` line. The text
is the same for `--jobs 6` and `--jobs 2`.

**Cost** (`bench --jobs 6`, interleaved runs of `main` (3f73f8f) and this branch on the VM loaded
by other jobs at 10 to 11: the times are noisy and the coordinator's measurement on a quiet
machine decides): OpenTTD process CPU 18.97-19.25 s against 18.94-19.36 s, wall 8.8-9.9 s
against 9.8-10.3 s, peak RSS 376-394 against 388-398 MB; recognition itself takes 70-85 ms of
wall time at open in `libsig match` (signatures 52-60 ms on 6 threads, 150 ms on one; files 3-5
ms; matching 14-18 ms). Godot (mingw: no file of its family, nothing read or computed): CPU
113.3-113.4 s against 113.0-113.6 s, peak RSS 1,097-1,116 against 1,079-1,142 MB, the same
output. Shipped data: 2.86 MB in the executable.

## 9. Not done, limits

- **Recall across builds is low.** A runtime build none of the files has (GZDoom's UCRT
  19.13, OpenTTD's 19.30) names only code that did not change between builds, and the rules that
  keep the precision (look-alikes, templates, unchecked calls only in exact files) refuse most of
  it. More builds' files are the remedy: `libsig build` on any program with its PDB, or on the
  runtime DLLs of more `vc14_runtime` releases (`tools/fetch-dlls.py`).
- **Look-alikes stay unnamed**: functions of identical code (template instances over other
  arguments, `std::`dynamic initializer for 'initlocks'' ×1,000 in OpenTTD, the funclets) get
  candidates at best. Half the runtime functions left unnamed on the inputs with their own
  build's files are such groups (OpenTTD with the shipped files: 1,842 crt functions with
  candidates against 1,476 with none).
- **Template instances need their calls**: named only by their call context, at the cost of 15
  % of the names measured (they were half of the wrong names).
- **Not recognised**: functions discovery cuts differently (a leaf taken into its tail caller,
  a hot-patch start two bytes late: DISCOVERY.md), functions of other libraries (vcpkg's,
  bundled ones: only toolset runtimes are built into files; `libsig build --whole` or symbols
  and archives make files for any), the standard library compiled into the program's own
  objects (below), a `/MD` program's runtime (it is imported: only `msvcrt.lib`'s static part,
  obs64's 113 functions, is there to name).
- **Standard-library templates in the program's own objects** (measured with `libsig build
  --own-std`): between OBS's two programs (the same toolset and project), 20 of the 131 `std::`
  instances of `obs-browser-page.exe` have code identical to an instance in `obs64.exe`, and 1
  gets a name (the others are look-alikes or template instances): no signature of these
  survives other template arguments, and none is shipped.
- **Discovery's boundaries are part of the signature**: a change of discovery that changes
  function boundaries or blocks (a fix of the hot-patch start, of tail-called leaves) changes
  signatures; the shipped files must then be built again (`tools/build-data.sh`). The corpus
  test `msvc_corpus_precision` (`crates/fd-pipeline/tests/libsig.rs`) fails when the shipped
  files no longer name `obs-browser-page.exe`'s runtime.
- **mingw and Linux**: the code builds files from symbols and archives (tested on ELF), but no
  file is shipped for them: Godot's runtime is GCC-compiled mingw-w64 and libstdc++ of three
  builds, which zig's mingw (clang, libc++) does not reproduce.
- **Why not Ghidra's Function ID databases**: their hashes are computed by Ghidra's own
  disassembly over Ghidra's code units (a full hash of the masked instructions, a specific hash
  over more), with Ghidra's masking; fast-decomp's signature masks other places and hashes
  discovery's blocks, so no entry of theirs can be compared with a signature here. Converting
  them would need Ghidra's database reader and its disassembler, and would still give names
  only for the builds it covers (Visual Studio 2019 at the newest).
