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

Status: `likely`. A recognised name is a name and a prototype, nothing else: the function's body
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
C function of the name (`memset`, `strlen`, `qsort`), the function gets that prototype as its own
(`likely`, as for a symbol named like a library function: INTERFACE.md section 3), with
`noreturn` dropped, and a direct call of it gets the prototype's C types in the type stage, as a
call of the import would: the statically linked `memset` prints `void *memset(void *Dst,
uint32_t Val, uint64_t Size)` and its callers pass it a pointer, an integer and a size. Names of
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

A function is the one discovery found: its blocks, in address order, overlaps once. The same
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
   a program's own code, it has at least 16 bytes that are not masked, its name is no template
   instance, and no file of the family (any toolset) gives the same code another name or marks it
   as own code (`has_twin`).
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
them: 217 wrong of 831 names on OpenTTD; after: 0 of 224):

| Rule | What it removed (measured) |
| --- | --- |
| look-alikes in the program | template instances identical across arguments (`use_facet<…>` ×30, `type_case_integer_parse_into_buffer<…>` ×5 on OpenTTD), funclets of one shape |
| calls before code for functions that call | wrappers whose code is the same and whose callees differ: `_wcsicmp`/`_stricmp`, `_gmtime64`/`_localtime64`, deleting destructors |
| unchecked only from exact files | a function whose code stays while its callees change between builds (`write_string` of two UCRT builds) |
| templates need their calls | `basic_streambuf<char>`/`<wchar_t>`/`<unsigned short>::_Init`, `codecvt<…>::do_length`, `basic_string<…>::_Tidy_deallocate` of other arguments: 10 of 19 remaining wrong names, at the cost of 15 % of the names |
| twins in any file | two constructors whose code differs only by their vtable's (masked) contents; `_localtime64` named from a file that has only `_gmtime64` |
| funclets left out | `$fin$0` funclets of a lock release, identical in dozens of CRT functions |

The lengths: wrong names were spread over every length bucket once these rules applied (section
8), so the thresholds are low; 16 is where code that short (`xor eax, eax; ret`-sized bodies plus
a reference) is no evidence at all, 64 for the unchecked rule is where its wrong names stopped
in the measurement (one at 64-96 of 1,390 unchecked names across the inputs).

## 7. Shipped files and their provenance

`crates/fd-libid/data/msvc/`, embedded with `include_bytes!` behind the `msvc-signatures`
feature (on by default; `cargo build --release -p fd-cli --no-default-features` builds without
them), made by `crates/fd-libid/tools/build-data.sh` from the corpus' six MSVC inputs and the
runtime DLLs `tools/fetch-dlls.py` fetches (conda-forge's `vc14_runtime` packages, the PDBs
from Microsoft's symbol server). Provenance, and what the owner must decide:
`crates/fd-libdata/NOTICE.md` and [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md).

SHIPPED_TABLE

## 8. Measurements

MEASUREMENTS

## 9. Not done, limits

LIMITS
