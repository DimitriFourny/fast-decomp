# Names: demangling, C identifiers, debug names

Names are most of what makes decompiled code navigable. `crates/fd-names` turns a raw symbol name
into its demangled forms and a C identifier, gives RTTI class names, and reads the names of debug
information (PDB, DWARF); `fd-pipeline` builds one name table per session from it and uses it in
every output ([PIPELINE.md](PIPELINE.md), [CLI.md](../reference/CLI.md)).

```rust
let mut d = fd_names::Demangler::new();                      // one per thread, buffers reused
let n = d.demangle("_ZNK4Rect4areaEv", fd_names::Format::Elf);
// n.full "Rect::area() const", n.short "Rect::area", n.ident "Rect__area",
// n.params "() const", n.scheme Itanium, n.kind {function}
let class = d.rtti_class(b"N5Godot4NodeE");                  // "Godot::Node", "Godot__Node"
let (id, info) = fd_names::pdb::read(&pdb_bytes, image_base, &section_rvas)?;
let info = fd_names::dwarf::read(elf_file_bytes)?;           // DebugInfo { functions, data, notes }
```

## 1. Schemes

| Scheme | Recognised by | Demangler | Input limit |
| --- | --- | --- | --- |
| Itanium C++ (gcc, clang, mingw) | `_Z` | own (`itanium.rs`) | 16 KiB |
| MSVC C++ | `?` | `msvc-demangler` 0.11.0 | 1 KiB |
| Rust legacy | `_ZN…17h<16 hex>E` (the hash component tells it from C++) | `rustc-demangle` 0.1.28 | 4 KiB |
| Rust v0 | `_R` | `rustc-demangle` | 4 KiB |
| Plain | anything else, and every name a demangler refuses | — | — |

Decorations handled before demangling: the leading `_` of Mach-O names (`__ZN…`, `_main`), PE
`__imp_` (an import slot: kind `import-slot`, `__imp_` kept in front of each form), ELF versions
(`@GLIBC_2.2.5`, `@@VER`: kept at the end of the full form only; not for names starting with `?`,
whose `@` is MSVC syntax). gcc clone suffixes (`.cold`, `.isra.0`, `.part.0`, `.constprop.0`,
`.lto_priv.0`, numbers) are part of the Itanium grammar here, printed as `c++filt` does
(`bar() [clone .constprop.0] [clone .isra.0]`); a plain name keeps them as written.

**Forms** of every name (`Demangled`):

- `full`: as `c++filt` (binutils, verbose: `std::basic_string<char, std::char_traits<char>,
  std::allocator<char> >` for `Ss`) prints it; `undname`-style for MSVC without access
  specifiers and calling conventions (`int Rect::area(void) const`); `rustc-demangle`'s with hash.
  At most 4 KiB, then cut and ended with `…` (kind `truncated`).
- `short`: the qualified name without parameters, return type and ABI tags; template and generic
  arguments longer than 40 characters as `<…>`; `std::string` for `Ss`; lambdas as
  `{lambda#1}`; the special-name prefix kept (`vtable for Rect`). At most 1 KiB.
- `ident`: the C identifier, before uniqueness (section 2).
- `params`: the parameter list and qualifiers as `full` prints them (`(int, char const*) const`),
  or a Rust legacy hash: what tells overloads apart.
- `kind`: a set of `function ctor dtor operator conversion vtable vtt typeinfo typeinfo-name thunk
  guard tls lambda local clone template truncated import-slot string`.

**RTTI class names** (`rtti_class`): an Itanium `<type>` as `type_info` stores it (`9Separator`,
`N5Godot4NodeE`, `St9type_info`, `6VectorIiE`; also the class part of a `_ZTV` symbol), or an
MSVC type descriptor name (`.?AVWindow@@`, demangled as the type of a variable `?x@@3VWindow@@A`
and cut to the type).

### The Itanium demangler

A recursive-descent parser over the grammar of the Itanium C++ ABI into a tree of `Copy` nodes in
reused arrays (nodes, lists, substitutions, template arguments), then three printers over the
tree. Per name it allocates nothing once the arrays have grown. Template parameters stay symbolic
until printed and are resolved in the innermost function template being printed (as `c++filt`
does: a substitution of `T_` is "`T_`" wherever it is used), with forward references for
conversion operators (`cv T_` before the arguments), packs and pack expansions (`Dp`, `sp`,
`sZ` counted), reference collapsing (`T&&` with `T = int&`), `auto:N` inside generic lambdas,
literals as `c++filt` writes them (`5`, `5u`, `5ul`, `(char)97`, `(Enum)0`), `decltype`,
the common expressions (operators, calls, casts, `sizeof`, member access, folds, `sr` names),
`I…E` argument packs of older compilers, special names (vtables, VTT, typeinfo, thunks with their
call offsets, guard variables, reference temporaries, construction vtables, TLS init and wrapper,
transaction clones, hidden aliases, template parameter objects).

Bounds: recursion depth 160 in the parser and the printers, 32,768 nodes, 131,072 node visits per
print (substitutions make the tree a DAG whose printing can be exponential), and the output
limits above. A name over a bound is not demangled (or is cut, for the output limit).

**Against `c++filt`** (binutils 2.44), all 105,295 distinct Itanium names of `big/node`: 105,231
identical. Of the 64 others, 41 are cut at 4 KiB, 6 are names `c++filt` cannot read
(`_ZGR…_` reference temporaries of internal-linkage names), 17 differ: 16 local entities whose
template parameters `c++filt` resolves in the scope where it first printed a substitution
(`std::once_flag::_Prepare_execution::_Prepare_execution<…>(void (&)())` there, `(…lambda…&)`
here, which is the parameter type of that constructor) and one expression (`std::addressof<…>(…)`
dropped). `small/cpp-gcc-O2`: 62 of 62 identical. Spacing follows `c++filt` (`> >`, `void (*)(int)`,
`char const (&) [24]`), also its `>>` after an empty trailing pack.

**Why not `cpp_demangle`** (0.5.1, measured on node's names): one mutated name took 252 ms and
92 MB; it drops parameters (`pair<char const (&) [24], …>(node::builtins::BuiltinSource&&)` lacks
the first), prints vtables as `{vtable(…)}`, puts return types inside template arguments of local
names, and failed on 1,272 of node's names (nesting limit). 4.2 µs per name against 2.4 here.

**MSVC and Rust crates**: 1,000,000 mutants (and explosive names) through every scheme, no panic,
at most 1.6 ms and 384 KB per name (debug build, 1 MiB stack). `msvc-demangler` recurses without
a limit (`PEA` repeated 800 times, 2.4 KB, overflows 1 MiB of stack: measured), hence the 1 KiB
limit for MSVC names; MSVC itself replaces names over 4 KiB by an MD5 form. Rust v0 on a rustc
1.100 build (661 names): identical to `c++filt -s rust` except 15 where `rustc-demangle` keeps a
`.0` suffix. No corpus binary has Rust symbols (`zig` has no symbol table, `bun` no Rust).

## 2. Identifiers

The body of a decompiled function is C: every name it prints is an identifier, unique in the
image, the same in every run and as stable as possible across versions of the image (a mod's notes
refer to these names). The demangler spells the candidate (`Demangled::ident`) from the tree
(Itanium) or from the short text (MSVC, Rust):

| Name | Identifier |
| --- | --- |
| `a::b::c` | `a__b__c` (components joined by `__`; leading `_` of a later component dropped: `std::__cxx11` → `std__cxx11`) |
| `name<args>` | `name_` and the arguments' text with `*` → `ptr`, `&` → `ref`, `-` → `neg`, anything else outside `[A-Za-z0-9_]` → `_`, runs collapsed (`std__vector_int_std_allocator_int`); over 32 characters `T` and the FNV-1a hash of the text (`std__map_T1e76f84a`) |
| constructors `C1`/`C2`/`C3` | `Rect__Rect`, `Rect__Rect_base`, `Rect__Rect_alloc` |
| destructors `D1`/`D2`/`D0` | `Rect__dtor`, `Rect__dtor_base`, `Rect__dtor_deleting` |
| operators | `operator_add`, `operator_shl`, `operator_call`, `operator_index`, `operator_new_array`, `operator_int` (conversions), `operator_lit_km` |
| `(anonymous namespace)`, lambdas, unnamed types | `anon`, `lambda_1`, `unnamed_1` |
| local names `f()::x` | `f__x`; string literal `f__string_literal` |
| special names | `Rect__vtable`, `Rect__typeinfo`, `Rect__typeinfo_name`, `Rect__VTT`, `f__x__guard`, `Derived__f__thunk` (`vthunk`, `covariant_thunk`), `x__tls_init`, `A_in_B__construction_vtable` |
| clone suffixes | `bar_cold`, `bar_constprop_0_isra_0` |
| MSVC specials | `` `vftable' `` → `vftable`, `` `scalar deleting destructor' `` → `scalar_deleting_destructor`, `` `anonymous namespace' `` → `anon` |
| Rust | `core__fmt__write`, `{{closure}}` → `closure`, `<A as B>::f` → `A_as_B__f` |
| plain | the name, characters outside `[A-Za-z0-9_]` as `_`, `_` before a leading digit |

The session's table (`fd-pipeline/src/names.rs`) then applies four rules to all the names of the
image (functions, imports, data symbols, debug names):

1. A plain name that is a usable C identifier is its own (`main`, `memcpy`, `sqlite3_open`).
2. Every other name takes its candidate; a reserved one (the emitter's names, `v1`, `rdi`,
   `sub_<hex>`, the prelude's helpers, C keywords: PIPELINE.md, "C names") gets `_` after it
   (`v1_`), and when its prefix is reserved whatever follows (`local_x`, `fd_init`) `x_` before it.
3. When several names, other than ELF versions of one name, give the same candidate, each one not
   of rule 1 gets `_` and its disambiguator: its parameter list spelled (`Rect__area_int`,
   `Rect__area_void`, `Rect__area_void_const`) up to 64 characters, a Rust legacy hash's first 8
   digits (`drop_in_place_h1a2b3c4d`), else `h` and the FNV-1a hash of the raw name.
4. What still collides gets `_2`, `_3`, … in the order (rule 1 first, canonical name).

Then names that several functions or data objects at different addresses share (static functions
of two files: `helper`) are numbered by address: the lowest keeps the identifier, the next ones get
`_2`, `_3`. Import thunks are their import and keep its identifier.

**Stability.** Each identifier depends only on the names that give the same candidate: adding,
removing or moving unrelated functions changes nothing, and the order of the symbol table does not
matter (tested). What can change an identifier: a new overload of the same name (rule 3 then
suffixes every non-plain member, so `Rect__area` becomes `Rect__area_void`; the bare form is not
kept for one of them because which one would be arbitrary), identical parameter lists in one
group (rule 4), and two functions of one raw name at different addresses (numbered by address:
the only key there is). Hashes are FNV-1a of text, fixed across machines and versions.

## 3. Name sources and trust

**The project** ([PROJECT.md](../reference/PROJECT.md)) comes first: a function or global the project names
has that name (source `user`), spelled as an identifier by the rules of section 2 (`Player::
take_damage` → `Player__take_damage`). The project's names are given right after the image's own
names and before the class model's, the strings' and the registration tables' (which then avoid
them: `_2`); the identifiers the project's names replace are freed first (a swap of two names
works). A project name that is reserved or another name's identifier gets `_2` and is reported
(`project check`: `name-taken`; `annotate` refuses it, saying which name has it). The header shows
what it replaced (` * name: list_sum (user); replaces sub_14d0 (…)`).

Then, in this order (the first that has one): its symbol or export
(`symbol`, `export`), the import its thunk jumps to (`import`), the debug information (`pdb`,
`dwarf`). A name from the image's own tables wins over debug information: symbols are what the
linker resolves; a DWARF name of a clone (`foo` for `foo.part.0`, 165 of 1,973 functions on a `-g`
SQLite) is less precise than the symbol. The source is in each header (` * name: _ZNK4Rect4areaEv
(symbol); C name Rect__area`, ` * name: sqlite3_open16 (pdb)`), in `index.tsv` (`source`) and in
`fast-decomp functions`.

A function none of these name gets, when the class model gives one ([CLASSES.md](CLASSES.md)
section 8), its derived name, source `vtable`, trusted below every other source and above
`sub_<hex>`: `Window::vf12` / `Window__vf12` (one owner and slot), `Label::~Label` /
`Label__dtor`, `Label::~Label (deleting)` / `Label__deleting_dtor`, `Label::Label` / `Label__ctor`
(`_2`, `_3` by address for further candidates), `<target>_thunk`. A function folded into the slots
of unrelated classes gets none (its owner is ambiguous; the header lists the classes). The header
says where the name comes from (` * name: Window::vf12 (vtable); C name Window__vf12`); a function
with a name of its own keeps it, and its header shows its class role beside it. Vtables
themselves are named after their demangled RTTI or `_ZTV` class (`vtable_Separator`,
`vtable_Godot__Node`, a secondary table `vtable_Rect_16`, a repeated name with the address).

**Stability of derived names**: the owner class's identifier and the slot number only; unrelated
classes never change them; a new virtual function in a base renumbers the slots after it, and
`class_<hex>` (a class without an RTTI or symbol name) changes with its vtable's address.

Right below debug information comes **library recognition** ([LIBID.md](LIBID.md)): a
statically linked library function recognised by its code gets the library's name (source
`library`, `likely`; ` * name: memset (library signature, likely: MSVC 14.38 vcruntime140.dll)`),
demangled and spelled as identifiers like any other name of the image (it is collected with the
debug names, before identifiers are assigned). Below it, and above the class model, come two
`likely` sources from the program's own data (sections 5 and 6): the function's reporter calls (`string`: ` * name: Control::get_minimum_size
(string, likely)`) and registration tables (`table`: ` * name: pairs (registration table,
likely)`). The full order: `symbol`, `export`, `import`, `pdb`, `dwarf`, `library`, `string`,
`table`, `vtable`. Why strings rank below debug information and above vtables: a symbol or a debug
name is what the compiler called the function (measured exact), a library signature's name is
right for 99.5 % or more of the functions it names on every input measured (LIBID.md section 8),
a string name for 93–98 % (section 5), and a slot name is no name, only a position. A
string name does not discard the slot: an unqualified method name is placed in the slot's class
(`Control::vf91` + `"get_combined_minimum_size"` → `Control::get_combined_minimum_size`), and the
header keeps the slot (` * class: Control (slot 91, introduced; …)`). Over a constructor,
destructor or thunk the class model's name stays (it says what the function is; a string there
is code inlined into it). A table name is the name a script calls the function by (`print` for
`luaB_print`): below the function's own strings.

## 4. Debug information

**PDB** (`pdb.rs`, own reader): the PE's CodeView record names the PDB (path, GUID, age). It is
looked for at the path the linker wrote when absolute, then by its file name next to the image;
`--pdb PATH` (`Options::pdb`) names it explicitly. The PDB matches when its GUID (information
stream) equals the record's and so does the age of its DBI stream (`PdbIdentity::matches`), as
Microsoft's debuggers match: the linker writes the record's age into both the information and
the DBI stream, and tools that rewrite a PDB after the link increase only the former (the
symbol server's `vcruntime140.amd64.pdb` has information-stream age 7 and DBI age 1 for an
image whose record says 1); without a DBI stream the information stream's age is compared. An
explicit PDB that does not match is an error (the session does not open), one found by itself
is reported (`fast-decomp: FILE: … does not match the image: …: not used`) and ignored; an
image without a record cannot be checked and refuses `--pdb`. GUIDs print as Windows writes
them (`8D2E8E50-715B-4CD5-9013-5D99E9EB7109`, `pdb::guid_text`: the first three fields are
little-endian in the file). Read: the MSF
directory, the information stream, the DBI header and module list, the section headers stream
(section number and offset to address; without it, the image's sections), the symbol record stream
(`S_PUB32` functions and data, `S_GDATA32`/`S_LDATA32`), each module's `S_GPROC32`/`S_LPROC32`
(and `_ID` forms through the IPI stream) with the `S_LOCAL` records flagged as parameters directly
in the procedure (nested blocks and inline sites skipped), and procedure types (`LF_PROCEDURE`,
`LF_MFUNCTION`, `LF_ARGLIST`, names of simple types, pointers, modifiers, structures, unions, enums,
arrays). A public symbol's (decorated) name wins over the procedure's; the procedure gives the
parameters. Refused: PDBs whose addresses need OMAP (post-processed images). Not read: line
information, type layouts, the hash streams, `S_REGREL32` parameters of unoptimised MSVC code, old
`_ST` records. Robustness: every offset and count checked; streams at most the file's size, all
copies together at most 4 × the file (a directory can name one block many times); 20,000 mutants
of a PDB the test writes and 2,000 of each corpus PDB: no panic, at most 9.4 ms. The `pdb` crate
(0.8.0, last release 2022) panicked on 2 of 3,000 mutants of `lua-pe-O2.pdb` (an addition overflow
in `omap.rs`), hence the own reader.

**DWARF** (`dwarf.rs`, through `gimli` 0.34.0): the `.debug_*` sections of an ELF, found through its
section headers (`fd-image` keeps only loaded sections). Read: every compilation unit's
`DW_TAG_subprogram` with code (`DW_AT_low_pc`, else the first range: gcc lists the main part before
`.cold`), named by `DW_AT_linkage_name` (`DW_AT_MIPS_linkage_name`) else `DW_AT_name`, directly or
through `DW_AT_specification`/`DW_AT_abstract_origin`; its `DW_TAG_formal_parameter` children
(names, type text, `this` included) and `DW_TAG_unspecified_parameters` (`...`); variables outside
functions whose location is one `DW_OP_addr`/`DW_OP_addrx`. Not read: line tables, other locations,
type units, split DWARF, references to other units, `.gnu_debuglink` files; compressed sections are
reported and skipped. 100,000 mutants of a fixture's debug sections: no panic, at most 2 ms.

**Parameters for the emitter.** `Session::param_name(id, index)` (declaration order),
`Session::param_name_in(id, reg)` (the parameter an argument register carries: Win64 by position,
System V by position within the register's class, `None` past a structure passed by value) and
`Session::debug_function(id)` (all parameters with type text and a class: `Int`, `Float`, `Other`)
expose them; `fd-pipeline/src/facts.rs` (the emitter's facts) would take `ParamFact::name` from
`param_name_in` when the interface gives none. The header prints the
prototype: ` * debug info (dwarf): int scale(int value, int factor)`.

## 5. Names from strings (reporter calls)

Programs pass their own source locations to error and assertion functions: Godot's
`_err_print_error("get_combined_minimum_size", "scene/gui/control.cpp", 1689, "Condition …")`,
glibc's `__assert_fail("n > 0", "lapi.c", 120, "lua_pushvalue")`, mingw's `_wassert(L"…",
L"x.c", 12)`, OpenSSL's `ERR_set_debug(file, line, func)`, OpenTTD's `NotReachedError(line,
file)`. `fd_names::strnames` (`crates/fd-names/src/strnames/`) finds these functions from the
image alone (no list of engine names) and turns their calls into facts about the calling
functions; `fd-pipeline/src/strnames.rs` puts the facts in the name table, the headers and
`index.tsv`. Everything here is `likely`, presentation only: no IR, `Summary` or text meaning
depends on it.

```rust
let names = StringNames::build(&Input { view: &view, runs: &statics.runs, program, convention: WIN64 });
for r in &names.reporters { /* callee, roles[k], stats[k] */ }
if let Some(f) = names.of(id) { /* f.files (path, first..last line), f.names, f.name(), f.rule() */ }
let print = names.registered_name(entry);                // section 6
```

**Strings** (`text.rs`, strict grammars). A *source path*: path characters only (letters, digits,
`_ - . / \ : + ~ @`, inner spaces), a source extension (`c cc cp cpp cxx c++ m mm cu rs zig`, or a
header `h hh hpp hxx h++ inl inc ipp tcc tpp`), optionally `:LINE` or `(LINE)` after it (node's
`../src/node.cc:123`), UTF-8 or UTF-16 (fd-data's runs say which); `./` dropped. A *function
name*: a qualified name of identifiers with template arguments, `~X`, `operator…`, lambdas (MSVC
`<lambda_1>`, gcc `{lambda(int)#1}`, clang `(lambda)`, `(anonymous class)`), anonymous
namespaces and enclosing functions (`f(int)::…`), optionally a parameter list with qualifiers
and then a return type with specifiers before it (`virtual Size2 Control::get_minimum_size()
const`, `void __cdecl Foo::bar(int)`), gcc's ` [with T = int]` and clang's ` [T = int]` dropped;
a parameter list without a return type only for a qualified name (a constructor; `f(x)` is an
assertion's expression). Messages (`"Check failed"`, `"Condition \"x\" is true."`) are neither.

**The scan** (`scan.rs`, before the function phase, machine code only). (1) Path strings: the
string runs that read as a path (Godot 3,549). (2) Prescan: every function's bytes are searched
for `lea r64, [rip+d]` into a path string (and, where absolute addresses are not relocated, any
32-bit immediate into one): Godot 34,342 candidate functions. (3) Walk: each candidate block
that references a path is decoded from nothing known, with one value per general register and
per stack argument slot `[rsp+8k]` (unknown, an integer, an address: `lea`, an immediate with
address evidence, a load of a relocated pointer slot); then each successor of such a block from
its end state (compilers set a call's arguments in the blocks that jump to a shared `call`:
clang's tail merging). A call or tail call of a function or an import records its first 10
argument positions (System V `rdi rsi rdx rcx r8 r9` then the stack; Win64 `rcx rdx r8 r9` then
the stack past the shadow space) when one of them addresses a path. Calls clobber the ABI's
volatile registers and the stack slots; anything else not modelled clobbers what iced's
instruction information says it writes: a value can be missed, never invented. Every recorded
value holds on a real path (the block's own, or the predecessor's into it).

**Reporters and roles** (`roles.rs`). A callee is a reporter when one position holds a path at
4 calls or more, from 2 functions or more, and at half of all its calls or more (discovery's
call sites and tail edges: `fprintf`, which some calls give `__FILE__`, is none). Over the
calls that pass the path: *line*, a position with an integer in 1..1,000,000 at 80 % of them and
at least two values (of several, the most varied: a level takes few); *function*, a position
whose string reads as a function name at 80 % and takes two values or more; *message*, another
string at 50 %; *other*. `fast-decomp functions FILE --reporters` prints them with the counts.
Godot (abbreviated; positions 0 to 9, `paths/lines/strings/names/distinct`):

| Reporter | Calls | File calls | Callers | File | Line | Function | Message |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sub_1447a7540` (`_err_print_error`, `const char*` message) | 34,313 | 33,692 | 15,834 | 1 | 2 (3,408 values) | 0 (33,652 names, 5,297 values) | 3 |
| `sub_1447ab570` (`_err_print_index_error`) | 15,349 | 14,752 | 9,473 | 1 | 2 | 0 | 5, 6 (index and size expressions) |
| `sub_1447ddb30` (`_err_print_error`, `String` message) | 14,083 | 14,065 | 13,251 | 1 | 2 | 0 | 3 |
| `_assert` (mingw CRT import) | 4,094 | 4,059 | 1,312 | 1 | 2 | – | 0 |
| `sub_1447a7670` | 3,340 | 3,285 | 1,291 | 1 | 2 | 0 | 3 |
| `sub_1447bc460` | 1,312 | 1,295 | 1,118 | 1 | 2 | 0 | – |
| `sub_144f643e0` | 708 | 691 | 99 | 1 | 2 | – | 3 |
| 12 more (ANGLE, glslang, Vulkan memory allocator, mbedTLS …) | 1,468 | 1,412 | | | | | |

19 reporters, 75,108 reporter calls. OpenTTD: 2 (`NotReachedError(line, file)` 644 calls,
and `WindowDesc(…, file, …, line, …)`, a registration that records where it is declared, 156);
`big/ninja-msvc-nortti.exe` (ninja 1.12.1, MSVC `/GR-`) none: its release build has no
assertions and passes no `__FILE__` (one path string, the CRT's); node 23 (`__assert_fail`, OpenSSL's `ERR_set_debug` 7,233 calls with file, line and function,
`CRYPTO_malloc`/`CRYPTO_free` and their kin with file and line, absl's `RawLog`, libstdc++'s
`__glibcxx_assert_fail`).

**Facts and naming rules** (`rules.rs`). Per function: the files its reporter calls name with
their first and last lines (implementation files first, then by calls), and the function names
they carry. The name argument names the function *whose source holds the macro*, which after
inlining is not always the function it sits in. A source function is identified by its file,
its name as written (a `__PRETTY_FUNCTION__` tells overloads apart) and its lines: occurrences
whose line ranges overlap are one function (two `"resize"` of one file in disjoint ranges are
`Widget::resize` and `Label::resize`; an inlined copy carries lines of the original); its
*users* are the functions whose calls carry it. Names from header files and lambdas name
nothing (inline code: measured below). A function is named by **unique** (its calls carry one
name, no other function's do) or **unique-among** (several; exactly one of them no other
function's calls carry: the others are inlined helpers); otherwise it gets no name and the header
lists the candidates. Precision against the symbols of builds that have both (`cargo run
--release -p fd-names --example strnames_bench -- FILE --eval`):

| Binary | Reporter calls | Functions with a file | Named | Candidates only | unique: agree / named | unique-among |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| Lua 5.4 `gcc -O2 -DLUAI_ASSERT -DLUA_USE_APICHECK` | 1,028 | 284 | 245 | 39 | 214 / 231 (92.6 %) | 13 / 13 |
| SQLite 3.54 `gcc -O2 -DSQLITE_DEBUG` (one file) | 5,658 | 1,258 | 1,056 | 202 | 837 / 859 (97.4 %) | 185 / 189 (97.9 %) |
| `tests/reporters.cpp` gcc `-O2` / zig `x86_64-windows-gnu` | 18 | 10 | 8 / 8 | 2 | 5 / 5 | 3 / 3 |
| `big/node` (unstripped) | 14,410 | 5,501 | 2,315 | 1,228 | 2,001 / 2,077 (96.3 %) | 220 / 238 (92.4 %) |

Recall: of the functions whose calls carry their own name, 89 % (Lua 227 of 254), 87 % (SQLite
1,022 of 1,169) and 85 % (node) are named; the rest share their name with an inlined copy.
Files: the primary file is the DWARF file of the function's entry for 284 of 284 Lua functions.
**Where the rules are wrong** (all measured): a static helper inlined into a single caller whose
own code has no reporter call names that caller (`nilK` for `luaK_exp2K`, `sqlite3PcacheShrink`
for `sqlite3_db_release_memory`: the 17 + 22 + 76 unique errors above); in Godot, the
GDCLASS-generated `_setv`, `_getv`, `_get_property_listv`, `_notificationv` overrides inline
`_set`, `_get`, … and take their names (37 functions in `Object` slots 1, 2, 3, 7). Rules measured
and dropped: names from headers (node 4 of 15 right; Godot 697 of 846 were the `GDVIRTUAL`
macro's `_gdvirtual__X_call` helper inlined into the slot's override `X`); a lambda's name
(the function that defines it, when inlined); the last of several unique names in file order
(Lua 85 %, SQLite 79 %); the one function that carries a shared name alone (Lua 75 %, SQLite
71 %).

**Microsoft's compiler** (measured against the PDBs of the three MSVC games of
MSVC-GROUND-TRUTH.md, exports without the PDB; right: the PDB's name at the address ends with
the string's components): only OpenRCT2 names functions from strings (OpenTTD's and GZDoom's
reporters pass no function name). With link-time code generation a helper with one reporter
call is inlined into its callers often enough that `unique` on one call named the caller: 112
right of 167 names from one call (`OpenRCT2::MoneyEffect::create` for
`GameActions::ExecuteInternal`, `FreeImageList` for `GfxObjectFreeImages`), 91 of 92 from two
or more. So on an image of Microsoft's compiler (`Image::toolchain`) a `unique` name needs two
calls (`Input::unique_min_calls`): `unique` 194 right of 250 (77.6 %) → 82 of 83 (98.8 %),
`unique-among` 9 of 9 unchanged. On gcc's builds two calls would halve the names at the same
precision (Lua 129 named, 92.2 %; SQLite 451, 98.4 %), so they keep one. Registration-table
names (section 6) are the registered name, not the function's: GZDoom's 12 (`Thing` for
`PatchThing`) and OpenRCT2's 37 (`clear` for `ConsoleCommandClear`) are contained in the PDB's
name for 48 of 49 (`object_count` for `ConsoleCommandCountObjects`), none equal to it.

**With the class model.** An unqualified string name in a function the class model places in
a virtual slot takes the slot's class: `Control::vf91` + `"get_combined_minimum_size"` →
`Control::get_combined_minimum_size`, the slot stays in the header's class line. A string that
is a class's name alone (a constructor's `__FUNCTION__`) names that class's constructor
(`Tween::Tween`), and nothing in another class's slot (Godot: `NavMeshGenerator3D` inlined into
`GodotNavigationServer3D::init`). Over a constructor, destructor or thunk the class model's name
stays. A synthetic class (`class_<hex>`, no RTTI and no symbol) adds nothing to a method name:
the plain string name is used and the header keeps the slot; but qualified string names
(`virtual int Engine::start(int)`) of the methods in its slots name the class itself: when more
than half of them agree, `Session::class_hints()`, the header (` * class hint (strings, likely):
class_3da8 is Engine (5 of 5 methods' strings)`) and `functions --reporters` say so; the class
model is not changed. (Godot and OpenTTD have RTTI for their classes with qualified string
names: no hint there; the test's `-fno-rtti` fixture has one.) Cross-check on Godot against its source (tag `4.3-stable`): for 50 random
string-named slot functions the method declared at that slot position in the introducing
class's header (Itanium order: declaration order, a virtual destructor two slots) is the string's
method for 49 (the other: the inlined constructor above, since refused); slot groups with two or
more string names: 160 consistent, 6 not (the `Object` slots above, `Node::input` against an
inlined `_propagate_nonpositional_event`). Thirty other named functions read against the source:
the conditions of the messages in each header are in the named function's body, or come from
macros (`ERR_THREAD_GUARD`) and inlined templates (`list.h`, `cowdata.h`).

**Godot** (stripped, 137,813 functions): 34,201 functions with a source file; 8,359 named by
strings (5,711 had no name, 2,648 had the class model's `Class::vfN`; 2,668 of the names are
qualified, 16 constructors); 24,328 carry names but get none (mostly template helpers of
`core/templates/*.h` carried by thousands of functions); `sub_<hex>` functions 75,131 → 69,404.
OpenTTD (MSVC, no function strings): 684 functions with a file, 30 of 30 sampled lines hold the
`NOT_REACHED()`, `assert` or `WindowDesc(__FILE__, __LINE__, …)` of the call. Not handled:
node's own `CHECK`s pass a pointer to a static `{"../src/x.cc:123", "expr", "function"}` record
(2,411 such strings, 3,867 pointers to them in `.rodata`), as do Rust panics (`Location`) and
C++20 `std::source_location`: a location-structure argument is the next step.

**In the output.** Headers: ` * name: Control::get_combined_minimum_size (string, likely); C name
Control__get_combined_minimum_size`, ` * source (likely, from 3 reporter calls):
scene/gui/control.cpp:1689-1702, core/templates/vector.h:123`, ` * name from strings (likely,
unique): "get_combined_minimum_size" in scene/gui/control.cpp:1689; class Control from its
vtable slot` (or `; not used: the name comes from its symbol`), ` * signature (string, likely):
virtual int Widget::area() const`, ` * also contains code of (likely, inlined): operator[]
(core/templates/rb_map.h:678, in 64 functions)` / ` * contains code of (likely; no name: none is
this function's alone): …`. `index.tsv`: `source_file`, `source_lines`, `other_files`.
`functions`: a `source_file` column, `--source PATH` ("everything from this file"),
`--reporters`. Identifiers by the rules of section 2 (`Control__get_combined_minimum_size`, a
taken one `_2`, `_3` in address order); `--function`, call sites, `xrefs` and the C text use them.
**Stability**: a string name depends on the function's calls and on whether other functions
carry the same name (a new inlined copy elsewhere can take the name away).

**Cost** (Godot, 6 threads, a loaded machine): the build 0.31–0.36 s alone (scan 0.19–0.24 s,
rules 0.10–0.13 s), +5 to +20 MB; in a run, beside the class model, it adds 0 to 0.3 s of wall time
before the function phase; the C text grows by 8.9 MB (845.4 against 836.4 MB, +1.1 %); peak RSS
within the run-to-run noise (1,093–1,138 MB against 1,075–1,097). node 0.17–0.31 s, OpenTTD
14–73 ms, Lua 3–6 ms. Deterministic: sorted outputs, ids interned in address order (tested for 1,
3 and 4 threads and stripped against unstripped).

## 6. Registration tables

Read-only arrays that bind names to functions (`tables.rs`): Lua's `luaL_Reg {name, func}`,
Squirrel's `SQRegFunction`, command and filter tables. A table is a run of at least 3 records at a
stride of 16, 24 or 32 bytes in non-writable, non-executable data, each a pointer to an identifier
(`[A-Za-z_][A-Za-z0-9_.:-]*`, at most 64 bytes) followed by a pointer to a function entry (the
relocated slots, or every aligned word where addresses are absolute). Refused: a run whose
pairing is ambiguous (the word `stride − 8` before its first name, in the same section, also
points to a function: SQLite's `geopoly` table `{func, nArg, name}` reads as `{name, next
func}`), and a run whose functions repeat (fewer distinct functions than 3/4 of its records:
OpenTTD's 78 names with 3 handlers). Every registration is a header line (` * registered (likely)
as "print" in the table at 0x140063530 (23 entries)`); a function registered as one name that no
other function has gets it as its name (source `table`, below strings): Lua's `close` (the `io`
and the file tables) names nothing.

Measured (`strnames_bench FILE --tables`): Lua (gcc and PE) 12 tables, 145 entries, 115
functions named, each by the name it is registered under (104 of them are also in the symbol:
`print`/`luaB_print`; the others `__add`/`arith_add`, `_G`/`luaopen_base`); node 1 (V8's runtime
function table, 675 entries, 637 named, every symbol contains the name); bun 3 (36); Godot 1
(16: an image filter table); OpenTTD none (Squirrel's tables are in writable data). Frequent only
in programs that embed a script language.

## 7. Performance

Demangler, one thread, release build: 2.4 µs per Itanium name of node (105,295 names: parse
0.5 µs, full form 1.0 µs, short form and identifier the rest).

The session's table is built on first use, before a run's function phase, beside the data statics
(both use the pool). `cargo run --release -p fd-pipeline --example names_bench -- FILE --jobs N`
prints its wall and CPU time. node (104,144 functions, 77,848 of them demangled; about 140,000
distinct names with the data symbols): 0.49–0.52 s of CPU in all; on 6 threads, under load from
other jobs, 0.23 s of wall time at a load average of 4 to 7, and 0.5–0.6 s at 10 to 14 (no
parallel speed-up left). Its sequential part (identifier groups, the indexes, the address
numbering) is about 0.1 s of that CPU, so an idle 6-core machine should take about 0.17 s: not
measured, the VM was never idle. `bench` reports what the table adds to a run as the `names` phase.
Peak RSS of a node bench: +40 to +60 MB (830–860 → 890–920 MB). Godot (2 symbols, 597 imports):
7 ms of CPU; sqlite-pe-O2.exe with its PDB 3 ms. Queries allocate nothing: a hash lookup or a
binary search. The corpus PDBs read in 2–4 ms, node's DWARF in 10–16 ms.

## 8. Corpus results

- **PDB names on the PE builds** (`--pdb corpus/bin/pdb/…`): `sqlite-pe-O2.exe` 2,188 functions,
  788 named from the PDB, 98 import thunks; the PDB has 890 functions: the other 102 are the
  thunks (named by their import) and 4 unreferenced `jmp [IAT]` thunks discovery does not find (no
  call, no `.pdata`). `lua-pe-O2.exe` 1,338 functions, 919 from the PDB, 112 thunks, 2 PDB
  functions not discovered (unreferenced thunks). These PDBs come from `zig cc -g0`: the program's
  own objects have no debug records, only public symbols, so static functions stay `sub_<hex>`
  (1,302 in SQLite); the procedure records with parameters (482) are the runtime's. Against the
  ELF builds of the same sources, 277 of sqlite-gcc-O2's 1,604 symbol names (338 of Lua's 696) are
  PDB names in the PE; the rest are static.
- **`scripts/sig.py` on `sqlite-pe-O2.exe`**, Win64, with the PDB's names (the first time): 285
  functions compared (exported API functions), parameter count equal for 260 (256 of 275 proven,
  4 of 10 likely), 11 fewer, 14 more; void in the source but a value printed for 37 of 47 (78.7 %:
  exported functions have unknown callers, so return demand cannot make them `void`); result width
  agrees for 220 of 237.
- **DWARF against the symbol table** (`gcc -g -O2` SQLite and Lua): 1,973 / 688 functions; the
  same name as the symbol at the address for 1,808 / 670, a clone's symbol (`.part.0`, `.isra.0`,
  `.constprop.0`) for the other 165 / 18; no DWARF function without a symbol; symbols without a
  DWARF function: `.cold` parts and the C runtime's.

## 9. Limits

- MSVC names over 1 KiB, Itanium over 16 KiB, Rust over 4 KiB stay raw; full forms over 4 KiB are
  cut.
- 17 of node's names differ from `c++filt` (section 1).
- Swift, Objective-C, Mach-O dSYM, `.gnu_debuglink` files, D, other languages' manglings: plain.
- Debug information gives names and parameters only; types beyond their text are not read.
- A new overload changes the identifiers of its group (section 2).
- String names (section 5): a helper inlined into a single caller names that caller; names
  from headers and lambdas, location records passed by address (node's `CHECK`, Rust panics,
  `std::source_location`) and arguments set more than one block before the call are not used.
  Registration tables (section 6): only `{name, function, …}` with the name first, in read-only
  data.
