# Library data (`fd-libdata`)

What the decompiler knows about the functions and data a program imports: prototypes, `noreturn`,
record layouts, named constants, typed data symbols, per C ABI. The crate depends on no other crate
of the workspace. It answers questions about one import at a time; applying a prototype to a call
is `fd-analysis`'s job.

A prototype is a conditional fact: *if* this import is the function its name and library say, this
is its declaration. Nothing here authenticates the loaded library, and a fact about one import says
nothing about the rest of the image (a weak or unresolved import is the caller's concern: it does
not change what the library knows).

## API

```rust
let lib = Library::for_abi(Abi::Win64);                 // built once per ABI, then shared
let p: &Prototype = lib.lookup("__imp_CreateFileW", Some("KERNEL32.dll"))?;
p.name; p.ret; p.variadic; p.noreturn; p.convention; p.arg_rule; p.alloc_size;
lib.params(p)            // &[Param { name, ty }]
lib.types(p)             // &TypeTable holding p's TypeIds
lib.declaration(p)       // Display: "HANDLE CreateFileW(LPCWSTR lpFileName, DWORD dwDesiredAccess, ...)"
lib.family(p); lib.header(p); lib.provenance(p)          // "kernel32", "fileapi.h", the table's provenance line

lib.is_noreturn("abort@GLIBC_2.2.5", None)              // index only, no table decoded
lib.is_noreturn_symbol("_RNvNtCs..._4core9panicking9panic_fmt")   // names of non-imported functions
lib.variable("stdout", None)                            // &Variable { name, ty, is_const }
lib.record("struct stat")                               // &Record { name, size, align, is_union }, lib.fields(r)
lib.layout(lib.types(p), ty)                            // size and alignment, records included
lib.constant_set("open", 1)?.write(0x241, 32, &mut s)   // "O_WRONLY | O_CREAT | O_TRUNC"
lib.constant_set("mmap", 3)?.names_for(0x20, 32)        // MAP_ANONYMOUS, MAP_ANON
lib.is_fp_env_writer("fesetround")                      // calls that break premise P2
```

`import_name` is the name as the container spells it; `library` is the DLL name, soname or Mach-O
install path the import is bound to, when the container binds it (`None` otherwise).

### Types (`ctype`)

`TypeTable` interns `Type` nodes and hands out `TypeId`s (equal ids = structurally equal types).
`Type`: `Void`, `Bool`, `Int(IntKind)`, `Float(FloatKind)`, `VaList`, `Pointer { to, const_pointee }`,
`Array { of, count }`, `FnPtr(Option<SigId>)` (a function pointer; `None` when the signature is not
recorded), `Record(name)` (`struct stat`, `union sigval`, or the typedef name of a tagless record),
`Enum { name, underlying }`, `Typedef { name, to }`. `IntKind` keeps the C spelling (`Long`, `LongLong`,
`Int64`, `SizeT`, `WChar`...); width and signedness come from the ABI: `Abi::int(kind)`,
`TypeTable::scalar(id)` (typedefs and enums resolved: `Int { bits, signed }`, `Float { bits }`,
`Pointer`, or `None` for records and arrays), `TypeTable::layout`. `long` is 32 bits on Win64;
`wchar_t` is unsigned 16-bit there and signed 32-bit elsewhere; `long double` is x87 extended (16
bytes) on SysV and a `double` for the Microsoft and Apple arm64 runtimes. `display` /
`display_named` print C declarators (`void (*handler)(int)`, `char buf[16]`); a code pointer without
a signature prints as `fnptr_t` (ours: C has no such type).

**A `TypeId` is meaningful only in its own table.** Each family of declarations is decoded on its
own, into its own table (`lib.types(prototype)`, `lib.variable_types(variable)`,
`lib.record_types()`). Analysis that keeps library types must copy them into its own table.

## Lookup rules

1. **Decoration.** Win64: `__imp_` is removed. SysV: `name@VERSION` / `name@@VERSION` is split.
   Darwin: one leading `_` is removed (so `__exit` is C `_exit`), and a `$VARIANT` suffix
   (`$UNIX2003`, `$INODE64`, `$NOCANCEL`). Pass the raw symbol-table name; `lookup_c_name` takes a
   plain C name and applies no rule.
2. **Library identity** decides which *families* of declarations may answer:

   | given | accepted families |
   | --- | --- |
   | no library, no version | any family of the ABI, in priority order (name evidence only) |
   | ELF version `GLIBC_*` / soname `libc.so.N`, `libm`, `libpthread`, `libdl`, `librt`, `libutil`, `ld-linux-x86-64.so.2` | `glibc` |
   | ELF version `GLIBCXX_*`, `CXXABI_*`, `GCC_*` / `libstdc++.so.6`, `libc++abi.so.1`, `libc++.so.1`, `libgcc_s.so.1` | `cxx` |
   | any other ELF version node or soname | none |
   | Windows CRT DLL: `msvcrt`, `ucrtbase`, `msvcrNNN`, `vcruntimeNNN[_N]` (also with the debug `d`), `api-ms-win-crt-*` | `crt` first, then any Windows family |
   | Windows system DLL: one with a family, one of the 864 DLLs mingw-w64 has an import definition for, `kernelbase`, `ntdll`, `api-ms-win-*`, `ext-ms-win-*` | the family of that name first, then any Windows family |
   | `libstdc++-6.dll`, `libc++.dll`, `libgcc_s_seh-1.dll`, `libunwind.dll` | `cxx` |
   | any other DLL | none |
   | `/usr/lib/libSystem.B.dylib`, `/usr/lib/system/lib*.dylib` | `c`, `posix`, `darwin` (and `cxx` for `_Unwind_*`, which libSystem re-exports) |
   | `/usr/lib/libc++*.dylib`, `libobjc`, CoreFoundation, `libswiftCore`, `libswift_Concurrency` | `cxx`, `objc`, `corefoundation`, `swift-core`, `swift-concurrency` |
   | any other Mach-O path | none |

   DLL names compare without case, with or without directory and `.dll` / `.drv`. A Windows system
   DLL falls back to the other Windows families because the SDK headers form one C namespace
   (one declaration per name) while functions move between DLLs across Windows versions
   (kernel32 / kernelbase / API sets, xinput1_3 / xinput1_4).
3. **Aliases**, tried only when the name itself is not found, and only in C library families:
   - Win64: the CRT's POSIX names with and without one leading underscore (`wcsnset_s` →
     `_wcsnset_s`, `_foo` → `foo`). Never for names starting with two underscores.
   - SysV: `__isoc99_X` / `__isoc23_X` → `X`, and `X64` → `X` (large-file names; identical on LP64).
     Most of these are declared under their own name and need no alias.
   The returned `Prototype::name` is the declaration's name.
4. **Fortified and redirected glibc entry points** are rows of their own, keyed by linker symbol:
   `__printf_chk(int flag, const char *format, ...)`, `__memcpy_chk(dest, src, len, destlen)`,
   `__isoc99_sscanf`, `__xpg_strerror_r` (while `strerror_r` is the GNU function returning `char *`).
5. **Windows A/W pairs** are two functions with two rows (`LPCSTR` vs `LPCWSTR`); a missing one is
   not derived from the other.
6. `Prototype::convention` is `Swift` for the Swift runtime entries (name and noreturn only are
   usable); everything else uses the ABI's C convention.

## `noreturn`

`is_noreturn(import, library)` uses the identity rules above and is answered from the name index.
The set is the union of:

- declarations the headers mark noreturn (`abort`, `exit`, `_exit`, `_Exit`, `quick_exit`, `longjmp`,
  `siglongjmp`, `__assert_fail`, `__assert_perror_fail`, `__chk_fail`, `__longjmp_chk`,
  `pthread_exit`, `thrd_exit`, `err`, `errx`, `verr`, `verrx`, `__pthread_unwind_next`; Windows:
  `ExitProcess`, `ExitThread`, `FreeLibraryAndExitThread`, `RtlRestoreContext`, `RpcRaiseException`,
  `_endthread`, `_endthreadex`, `_invoke_watson`, `_invalid_parameter_noinfo_noreturn`, `__fastfail`;
  Darwin: `dispatch_main`, `xpc_main`, `pthread_exit`...). `tests/headers.rs` checks these both
  ways against the headers;
- open-decomp's hand-declared entries: `__stack_chk_fail`, `__cxa_throw`, `__cxa_rethrow`,
  `_Unwind_Resume`, `__cxa_pure_virtual`, `__cxa_bad_cast`, `__cxa_bad_typeid`,
  `__cxa_call_unexpected`, `__cxa_deleted_virtual`, `__cxa_throw_bad_array_new_length`,
  `_ZSt9terminatev`, libstdc++'s `_ZSt*__throw_*`, `__assert_rtn`, `objc_exception_throw`;
- **added by judgement** (`data/noreturn.txt`, each row with its reason; none is declared noreturn
  by the mingw-w64 headers):
  `kernel32`: `RaiseFailFastException`, `FatalAppExitA`, `FatalAppExitW`, `FatalExit` (documented
  to terminate the process); `ntdll`: `RtlExitUserProcess`, `RtlExitUserThread`, `RtlRaiseStatus`;
  `crt`: `_CxxThrowException`, `_amsg_exit`, `_assert` (msvcrt's assertion failure behind mingw-w64's `assert`: prints the message and calls `abort`).

`is_noreturn_symbol(name)` is for functions that are *not* imports (statically linked runtimes
that kept their symbols). It is name evidence only and must be treated as such: any C name some
table of the ABI declares noreturn, plus (all by judgement):

- `__stack_chk_fail` (static copies in libssp / mingw-w64);
- Go runtime: `runtime.throw`, `runtime.fatal`, `runtime.fatalthrow`, `runtime.fatalpanic`,
  `runtime.gopanic`, `runtime.panicmem`, `runtime.panicdivide`, `runtime.goPanicIndex[U]`,
  `runtime.goPanicSliceAlen|Acap|B`, `runtime.abort` (not verified against a Go binary here);
- Rust, by mangled path in both the legacy (`_ZN…17h<hash>E`) and v0 (`_R…`) schemes, plain function
  items only (no generic instance, no closure): `core::panicking::{panic_fmt, panic,
  panic_bounds_check, panic_nounwind, panic_nounwind_fmt, panic_nounwind_nobacktrace,
  panic_cannot_unwind, panic_in_cleanup, assert_failed_inner}`, `core::panicking::panic_const::*`,
  `core::option::unwrap_failed`, `core::result::unwrap_failed`, `core::cell::panic_already_borrowed`,
  `core::str::slice_error_fail[_rt]`, `core::slice::index::slice_index_fail`,
  `alloc::alloc::handle_alloc_error`, `alloc::raw_vec::{capacity_overflow, handle_error}`,
  `std::alloc::rust_oom`, `std::process::abort`, `__rustc::{rust_begin_unwind, rust_panic,
  __rust_alloc_error_handler}`: each of these has no `ret` instruction in a program built with
  rustc 1.100 (checked with `objdump`). Listed without that check, from their `-> !` signature:
  `core::option::expect_failed`, `core::cell::panic_already_mutably_borrowed`,
  `core::panicking::panic_misaligned_pointer_dereference`, `panic_null_pointer_dereference`, the
  older `slice_*_fail` names, `std::process::exit`, `std::panicking::{panic_with_hook,
  rust_panic_with_hook, begin_panic_handler}`, and the pre-`__rustc` symbols `rust_begin_unwind`,
  `rust_panic`, `__rust_alloc_error_handler`, `__rg_oom`.

## Data files

`crates/fd-libdata/data/`, embedded with `include_str!` (2.3 MB of text). Order in `src/data.rs` is
the priority order.

| files | content | origin |
| --- | --- | --- |
| `glibc/glibc.txt` | 2,792 functions, 32 data symbols, 161 records | generated: glibc 2.41 headers of this machine |
| `mingw/crt.txt`, `api.txt`, `api-winhttp.txt` | Windows CRT (1,616 functions) and 97 system DLLs (8,595 functions), 1,829 records | generated: mingw-w64 headers of zig 0.17.1 |
| `mingw/dlls.txt` | the 864 system DLL names | generated: mingw-w64 import definitions |
| `open-decomp/c.txt`, `posix.txt`, `darwin.txt`, `corefoundation.txt` | Darwin tables (macOS SDK 27) | extracted from open-decomp |
| `open-decomp/glibc.txt`, `c-extras.txt`, `cxx.txt`, `curated.txt` | hand-declared entries (fortified builtins, Itanium C++ ABI, ObjC runtime...) | extracted from open-decomp |
| `open-decomp/types-*.txt` | record layouts and constant values per ABI | extracted from open-decomp |
| `open-decomp/constants.txt`, `abi-typedefs.txt`, `fp-env-writers.txt` | constant sets per function parameter, ABI typedef columns, FP-environment writers | extracted from open-decomp |
| `open-decomp/crt.txt`, `kernel32.txt`, `user32.txt`, `advapi32.txt`, `ws2_32.txt`, `shell32.txt` | open-decomp's Windows tables: **not embedded**, used by `tests/tables.rs` as an independent extraction | extracted from open-decomp |
| `noreturn.txt` | noreturn additions | written here |

open-decomp serves its macOS-derived `c` / `posix` tables to every ABI; here they apply to Darwin
only. glibc differs from them in places (`strerror_r`), and the checks below can only vouch for a
table against the headers of its own platform.

### Format

Line-oriented text, one file = one header list and one typedef scope. `!` lines are directives:

```
!fd-libdata 1
!provenance <where the facts come from>            (kept from the source table; also !origin, !generator)
!headers <h0> <h1> ...                             rows name their header by index, in base 36
#DWORD=m                                           typedef definitions, before the first section
#LPCWSTR=^#WCHAR;
!family kernel32 win64 dll                         family name, ABIs it applies to, library rule
CreateFileW|#HANDLE;|lpFileName:#LPCWSTR;,dwDesiredAccess:#DWORD;,...||j
=stdout|*#FILE;||3                                 a data symbol: =name|type|c if const|header
!records win64
struct tagPOINT|8|4|s|4q|x:0:#LONG;,y:4:#LONG;     name|size|align|s or u|header|field:offset:type,...
=POINT|struct tagPOINT                             a typedef of a record
!constants win64
MEM_COMMIT=1000                                    hexadecimal, `-` for negative
!constant-sets            set|values/flags/octal|name,...|mask:name,...;...
!constant-args            function|param:set,...
!abi-typedefs darwin-arm64,sysv-amd64,win64        name|code|code|code
!noreturn kernel32                                 name|reason
!names <list>                                      fp-env-writers, noreturn-symbols, noreturn-rust-paths, system-dlls
```

A prototype row is `name|return|name:type,...|flags|header`. Flags: `n` noreturn, `v` variadic,
`f<i>` / `s<i>` the printf / scanf format parameter, `o<i>` `open`'s flag parameter, `a<i>`
`alloc_size` parameters, `S` Swift convention. Library rules: `libc`, `cxx`, `objc`,
`corefoundation`, `swift-core`, `swift-concurrency`, `dll` (the family name is the DLL's).
Rows of a section are sorted by name (bytewise), functions before data symbols; a name appears
once per family (the first source wins).

Type codes are prefix codes, the encoding of open-decomp plus `#`, `%`, `(…)` and `[N]` in
prototypes:

| code | type |
| --- | --- |
| `v c a h s t i u l m q r` | void, char, signed char, unsigned char, short, unsigned short, int, unsigned, long, unsigned long, long long, unsigned long long |
| `j k z y w o f d e` | int64_t, uint64_t, size_t, ssize_t, wchar_t, bool, float, double, long double |
| `x` / `p` | `va_list` parameter / function pointer of unknown signature |
| `*T` / `^T` | pointer to T / pointer to const T |
| `[N]T`, `[]T` | array |
| `@name;` | record: `struct x`, `union x`, or the typedef name of a tagless record |
| `%tag;k` | enum (tag may be empty) with underlying integer code `k` |
| `#name;` | typedef defined by a `#name=T` line of the file |
| `$name;` | ABI-dependent typedef (`mode_t`, `off_t`...), from the `!abi-typedefs` columns |
| `(R P1 P2…)` | pointer to function returning R; `.)` variadic, `?)` no prototype (`T (*)()`) |

`format::Reader` reads a file line by line into typed `Item`s and `format::write_item` prints an
item back; `tests/tables.rs` requires every file to read back byte for byte on the three ABIs.

## Building and laziness

`Library::build` makes one pass over the text of every file: directives, and for each row of a
section that applies to the ABI its name (and whether its flags say noreturn) into an
open-addressing index. No type is decoded. The prototypes of a family are decoded, into that
family's own `TypeTable`, when a lookup first selects the family (`OnceLock`); records when a record
is first asked for. Lookups hash the name once or twice and allocate nothing; the library is
`Sync` and has no lock on the read path. Everything is deterministic: tables depend only on their
text.

Measured on the 6-core VM, release profile (`cargo run --release -p fd-libdata --example libdata --
stats`, `... -- cold win64`; other agents were building at the same time, so ±30%):

| ABI | functions | index build | first build in a fresh process | decode every table |
| --- | --- | --- | --- | --- |
| win64 | 10,254 in 100 families | 1.9 ms | 3.0–4.2 ms | 14 ms |
| sysv-amd64 | 2,855 | 0.8 ms | 1.2 ms | 1.5 ms |
| darwin-arm64 | 3,150 | 0.9 ms | 1.6 ms | 1.6 ms |

Resolving all 597 imports of `godot-win64.exe` on a fresh library takes 5–9 ms (it decodes the 23
families the image imports from: kernel32, user32, crt...), then 190–350 ns per lookup; ELF
lookups take 80–120 ns (`FD_CORPUS=… cargo test --release -p fd-libdata --test coverage --
--nocapture`).

## Regenerating and extending

```sh
# open-decomp's tables (needs an open-decomp checkout and bun)
bun crates/fd-libdata/tools/extract-open-decomp.ts /path/to/open-decomp crates/fd-libdata/data/open-decomp
# glibc and Windows tables (needs zig; ZIG=/path/to/zig, default ~/.local/opt/zig/ziglang/zig)
python3 crates/fd-libdata/tools/gen-prototypes.py glibc   crates/fd-libdata/data/glibc
python3 crates/fd-libdata/tools/gen-prototypes.py windows crates/fd-libdata/data/mingw   # ~40 s
cargo test -p fd-libdata            # round trip, decode, header checks; review the data diff
```

`gen-prototypes.py` never parses C itself: it reads clang's JSON AST dump (`zig cc -Xclang
-ast-dump=json -fsyntax-only`) of one translation unit that includes the headers, and turns clang's
type spellings into type codes, keeping typedef names. A row is keyed by the declaration's linker
symbol (`mangledName`), so an assembler-renamed declaration describes the symbol it binds to.
Record sizes and member offsets are folded by clang into enum constants of a probe unit
(`sizeof`, `_Alignof`, `__builtin_offsetof`); records are emitted when a prototype, typedef or
other emitted record mentions them, members of anonymous members flattened into their parent,
bit-fields left out. Functions whose types the model cannot express (`_Float128`, `__int128`,
vectors, complex) are skipped and counted.

- **glibc**: headers of this machine (zig's bundled glibc headers are newer and declare the C23
  `fromfp` family with another return type than the 2.25 symbols every current binary uses), read
  with `_GNU_SOURCE` and `_FORTIFY_SOURCE=2`, and a second time as POSIX-only for the symbols only
  that mode declares. A declaration is kept when `libc.so.6`, `libm.so.6` or the loader exports the
  symbol. An exported name no header declares, at the address of exactly one declared function, is
  listed with that function's prototype (about 220 names: `__newlocale`, `__read`, `_IO_putc`...).
  To cover more headers, add them to `GLIBC_HEADERS` (and to `tests/headers.rs`).
- **Windows**: the CRT unit (`CRT_HEADERS`) is the family `crt`; the API unit (`API_HEADERS`) is
  split by DLL: a function belongs to the first DLL, in the order kernel32, user32, gdi32,
  advapi32, shell32, ole32, oleaut32, ws2_32, then by name, ntdll last, whose import definition
  (`lib-common/*.def[.in]`, `lib64/*.def`) exports it. `<winhttp.h>` conflicts with `<wininet.h>`
  and has its own unit and file. To cover another DLL, add its header to `API_HEADERS`.

What the generator added over open-decomp's Windows tables (5 DLLs + CRT, 3,705 functions): about
6,600 functions, among them gdi32 (380), ole32 (264), oleaut32 (372), opengl32 (355), shlwapi (271),
winmm (172), dbghelp (151), iphlpapi (147), comctl32 (115), imm32 (63), bcrypt (53), glu32 (52),
dwmapi (28), crypt32 (224), setupapi, rpcrt4, wininet, winhttp, hid, dsound, d3d9/11/12, dxgi,
dinput8, xinput, avrt, version, wtsapi32, userenv, uxtheme; typedef names (`DWORD`, `LPCWSTR`,
`HWND`), callback signatures (`WNDPROC`), records by value, and 1,829 record layouts.

## Validation

- `tests/headers.rs` re-declares the data in a translation unit that includes the real headers and
  lets the compiler judge (compatible types for prototypes, typedefs and data symbols;
  `_Static_assert` for record sizes, alignments, member offsets and constants; `-Werror=return-type`
  on one-call bodies for noreturn, both directions). Current results:

  | suite | compiler and headers | agree | known differences |
  | --- | --- | --- | --- |
  | glibc | gcc 14 on `/usr/include` | 3,010 declarations, 1,029 record fields | 11 |
  | windows-crt | zig cc on mingw-w64 | 1,662 | 0 |
  | windows-api | zig cc on mingw-w64 | 12,602 declarations, 11,861 record fields | 23 |
  | darwin (open-decomp's tables) | zig cc on zig's Darwin headers | 2,140, 771 record fields | 79 |

  Every difference is listed with its reason in the test (macro-renamed names, transparent unions,
  `volatile`, `_FloatN`; for Darwin: open-decomp lists `pthread_t` as `unsigned long`, `intmax_t`
  as `int64_t`, `jmp_buf` as `void *`, none of which changes where a value is passed, and two
  functions the newer SDK declares differently). Names the headers do not declare are counted, not
  checked (370 for glibc: the `__*_chk` builtins, aliases).
  A suite asserts only when this machine has the release the tables name in their provenance
  line (`getconf GNU_LIBC_VERSION`, `zig version`); with another release it prints its findings,
  and without the compiler it is skipped with a notice.
  The glibc suite uses another compiler than the generator and the same headers; the Windows suites
  use the generator's own inputs, so they check generator, format, decoder and printer end to end,
  not the headers themselves.
- `tests/tables.rs`: the generated Windows tables against open-decomp's extraction (its own
  generator, an older mingw-w64, Apple's clang): 3,602 functions in both, 0 differ in arity,
  variadic flag, or width and register class of any parameter or result.
- What these checks found while the crate was written: open-decomp's `struct epoll_event` layout
  (16 bytes; it is packed, 12); its `gettid` returning `long` (it is `pid_t`); zig's glibc headers
  declaring `fromfp` with the C23 return type; the macOS-derived `strerror_r` being served for
  glibc. All are fixed or shadowed in the embedded data (generated tables come first).

## Coverage on the corpus

`FD_CORPUS=/home/debian/fd-work/corpus cargo test -p fd-libdata --test coverage -- --nocapture`
(imports from `objdump -p`, `readelf --dyn-syms`, or the Mach-O symbol table; untyped weak ELF
references such as `__gmon_start__` and Mach-O's `dyld_stub_binder` are not counted):

| binary | imported functions with a prototype | unresolved |
| --- | --- | --- |
| `bin/sqlite-gcc-O2`, `sqlite-gcc-O2-distro`, `lua-gcc-O2`, `minigzip-gcc-O2`, `small/m-gcc-O2` | 65/65, 119/119, 83/83, 30/30, 8/8 | none |
| `bin/sqlite-clang-O2` | 62/65 | `__xstat64`, `__lxstat64`, `__fxstat64` |
| `bin/sqlite-pe-O2.exe` | 99/102 | `_set_new_mode`, `_seh_filter_exe`, `__p__commode` |
| `bin/lua-pe-O2.exe` | 110/114 | the same and `__intrinsic_setjmp` |
| `bin/sqlite-macho-arm64-O2` | 82/84 | `__strlcat_chk`, `__strlcpy_chk` |
| `bin/lua-macho-arm64-O2` | 81/82 (3/3 data) | `_DefaultRuneLocale` |
| `small/cpp-gcc-O2` | 23/33 | libstdc++ member functions, vtables |
| `big/godot-win64.exe` | **587/597 (98.3%)**, every import of 22 of its 23 DLLs | msvcrt startup internals: `__getmainargs`, `__set_app_type`, `_amsg_exit` (noreturn is known), `_lock`, `_unlock`, and the data `__initenv`, `_commode`, `_fmode`, `_timezone`, `_tzname` |
| `big/node` | 433/571 (75.8%), data 0/18 | libstdc++ C++ functions and data (143 mangled names), libgcc's `__divti3` family (`__int128`), the `__xstat` family, `__cxa_thread_atexit` |
| `big/bun` | 403/408 (98.8%), data 3/3 | `__xstat`, `__fxstat`, `__cxa_at_quick_exit`, `__strtod_l`, `__strtof_l` |
| `big/zig` | static, no imports | |

## Limits

- **Not declared by any header, so absent**: glibc's pre-2.33 `stat` entry points (`__xstat`,
  `__fxstat`, `__lxstat`, their `64` forms, `__xmknod`), common in binaries built before 2021 (each
  takes a leading `int` version argument); the msvcrt startup internals listed above; Darwin's
  `__strlcpy_chk` / `__strlcat_chk`. They need a hand-declared table like open-decomp's `glibc.h`,
  which this package deliberately did not write.
- **C++ library functions** (mangled libstdc++ / libc++ / MSVC names) have no prototypes: only the
  Itanium ABI runtime entries and a few `operator new/delete` manglings. `__int128` helpers of
  libgcc are not representable.
- The Windows CRT table is the UCRT view of mingw-w64's headers: a name those headers bind to
  another symbol (`_mkgmtime` → `_mkgmtime64`) is listed under the symbol only, and msvcrt-only
  exports the headers do not declare are missing.
- The glibc table reflects glibc 2.41 at each symbol's default version. A binary linked against a
  future version that changes a prototype under a new version node would get the old one: versions
  select the library, not the prototype.
- Darwin tables are open-decomp's (macOS SDK 27, not regenerable here): code pointers have no
  signature (`fnptr_t`), records passed by value were dropped by its generator, `pthread_t` is an
  integer, `environ` is not declared. CoreFoundation is not checked against headers (zig ships none).
- `alloc_size` and curated memory footprints: only open-decomp's tables carry `a<i>` flags; the
  generated tables do not (clang's JSON dump omits the attribute's arguments), and open-decomp's
  per-argument memory footprints, capture and `returns_argument` facts were not carried over.
- Constant sets (64) cover the 156 functions open-decomp curated; values exist only for the names it
  measured. Sets are keyed by C function name, not by family.
- Record layouts: members of unnamed record type (other than anonymous members) and bit-fields are
  gaps; a name defined differently by two headers that cannot be included together resolves to one
  of them (`URL_COMPONENTS`: winhttp's).
- `is_noreturn_symbol` is name evidence; mark what it feeds as such.
