# MSVC-compiled code

What an x86-64 PE built by Microsoft's compiler and linker looks like to each stage, and how each
handles it. Measured on the one MSVC binary of the corpus, `big/openttd-msvc.exe` (OpenTTD 14.1,
official win64 release: `RelWithDebInfo`, so `/O2 /Ob1 /Zi`, linked with `/DEBUG`, the static C
runtime `/MT`, no LTCG, no PDB available). Everything below that depends on this one file is
marked as such; a second MSVC binary (see the end) is needed to confirm it.

## What the linker leaves

- **`/DEBUG` without `/OPT:REF,ICF`.** `/DEBUG` makes `NOREF,NOICF` the default: every COMDAT that
  any object file instantiated stays in the image, referenced or not, and identical functions are
  not folded. OpenTTD: of 112,712 functions, 61,698 are referenced by nothing (no call, jump,
  relocated pointer, `lea`, or RVA in `.rdata`), and 37,700 have a byte-identical twin. They are
  real compiled code (16-byte aligned behind `int3` padding in 95 % of the cases, ending in `ret`
  or a tail jump); discovery finds them by the gap scan (stage 3, low confidence). What they are:

  | Unreferenced functions without a `.pdata` record | Count | What |
  | --- | ---: | --- |
  | leaf, 4 instructions or fewer / more | 31,866 / 14,308 | out-of-line copies of inline functions (`/Ob1`), getters, small constructors |
  | `lea rcx, [rdx+N]; jmp dtor` | 11,223 | FH4 unwind funclets that the FH4 tables do not use: FH4 names the destructor and the object's frame offset directly (`DtorWithObj`); 2,087 of the 2,095 distinct (destructor, offset) pairs appear in such entries |
  | `ret` / `ret 0` | 3,183 | empty functions |
  | `jmp f`, `jmp [IAT]` | 618 / 353 | forwarding functions and import thunks nobody calls |

- **`.pdata` for every non-leaf function.** The Win64 unwinder needs a record for every function
  that allocates stack, saves a register or calls; code without one is unwound as a leaf (return
  address at `[rsp]`). MSVC writes no record for leaf functions, splits functions into parts with
  **chained** records (`UNW_FLAG_CHAININFO`: shrink-wrapped saves, cold blocks), and gives every
  funclet its own record unless it is a leaf.
- **Jump tables in `.text`**, right after the function: 4-byte image-relative offsets
  (`lea r, [__ImageBase]; mov e, [r+i*4+rva]; add r, base; jmp r`), often two-level (a byte
  table of case numbers first). `_RDATA` holds the C runtime's `memcpy`/`memset` tables.
- **Statically linked runtime without names**: `__security_check_cookie`, `__chkstk`,
  `__CxxFrameHandler3/4`, `__C_specific_handler`, `_CxxThrowException`,
  `_invalid_parameter_noinfo_noreturn`, `memcpy` (SSE, AVX2 with `vpermd`), `strspn`
  (`pcmpistri`), `setjmp`/`longjmp` (x87 control word, MXCSR, `rdsspq`).
- **Control Flow Guard instrumentation without guard tables.** The load configuration says
  `CF_INSTRUMENTED` but has no function table and `DllCharacteristics` lacks `GUARD_CF`, so the
  loader never patches `__guard_dispatch_icall_fptr`: it stays `_guard_dispatch_icall_nop`
  (`jmp rax`), and `__guard_check_icall_fptr` a `ret`. 882 indirect calls go through the former.

## fd-image

- `.pdata` hints, chained records with their `chain_root`, handlers (unchanged).
- **Exception-handling data** (`msvc_eh.rs`): a handler is classified by its data, because the
  handlers are unnamed code: `CxxFh3` (`FuncInfo` magic `0x1993052x`), `CxxFh4` (compressed
  `FuncInfo4` in read-only data), `Seh` (scope table). A handler is classified only when every
  record naming it parses with every address in code and every table in read-only data;
  `__GSHandlerCheck` (a cookie offset) never is. The data lists the **funclets**
  (`Image::funclets()`): FH3/FH4 catch handlers (`addressOfHandler`, `dispOfHandler`), unwind
  actions (FH3 unwind map, FH4 entries of type "RVA"), SEH filters and `__finally` blocks. FH4's
  compressed integers, its separated IP-to-state maps and its handler-type headers are decoded
  as in `ehdata4_export.h`; reading is bounded by four times the file size. OpenTTD: 7 handlers
  (2 FH4 for 7,904 functions, 2 FH3 for 13, 3 SEH for 121), 6,401 funclet records (1,050 catch,
  5,233 unwind, 19 filters, 99 `__finally`) at 5,680 addresses. This image is **FH4** (the
  default since Visual Studio 2019); the 13 FH3 functions are runtime objects.

## fd-discover

| MSVC shape | Rule (DISCOVERY.md) |
| --- | --- |
| `ja cold_part` and a fall-through into the next part (chained records) | `Kind::CondOut`: the block is `Unknown` in the graph but both targets are exits, so the fragment rule merges the parts |
| chained parts that reach each other (a shrink-wrapped part runs into the epilogue part) | references from a part whose record chains to a live function count as that function's |
| leaf functions without a record | entered at depth 0 (the unwinder's leaf rule), so their `jmp [rax+N]` is a tail call (rule D1) |
| `movsxd r10, r8d; cmp r10d, 15; ja` | `zext(32, sext(32, x)) = zext(32, x)` in the prover |
| `cmp ecx, 29; ja; movsxd rax, ecx` | a guarded bound stays guarded through extensions, additions, shifts |
| `if (c == '\n') ...; switch (c + 1)` (dispatch block with two guarded ways in) | proven once per predecessor (2 to 4), the longest table of equal readings |
| `cmp edi, 5; ja; ... [base+rdi*4]` | a heuristic table is proven again with the forward register facts (`rdi` zero-extended on every way) |
| `movsx r14, byte [rbx]; cmp r14d, 33; ja` | a bound below the sign bit on the low half bounds the sign-extended value |
| two-level table in `.text` | its data range is the target table up to the highest index plus the index table (not one target per selector) |
| a chained record or gap candidate starting on a proven table | no function |
| funclets in the EH data | seeded as strong entries; `Function::funclet()` names the parent and kind |
| `jmp f`, `sub rcx, 16; jmp f`, `mov rax,[rcx]; jmp [rax+N]`, `jmp rax` | `Function::thunk()`: `Jump`, `ThisAdjust { delta }`, `VirtualCall { offset }`, `JumpRax` |

Results on OpenTTD (discover_stats; before → after this work): functions 115,350 → 112,712;
blocks ending `Unknown` 1,785 → 1; unresolved indirect jumps 778 (31 table-fed, 747 other) → 11
(3, 8); tables 507 (144 heuristic) → 534 (78); merged fragments 6,446 → 8,935; exits at an unknown
depth 23,452 → 82; indirect tail calls 161 → 902; noreturn functions 19 (all proven) and 31
calls taken not to return (rule D2, heuristic).

What is left, read by hand:

- 3 table-fed unresolved jumps: a two-level and two image-relative switches whose index or base
  register comes from another block in a way the chain does not connect.
- 8 other: `jmp [r8+rax]` into an array of 232-byte structures (a method pointer), `cmovne rax,
  r10; jmp rax` (two constant targets; and the C runtime's `cpuid` dispatch), `jmp rax` after `mov
  rsp, r11` (MSVC's epilogue form `lea r11, [rsp+N] … mov rsp, r11`, which the depth analysis
  does not follow), `jmp rdx` in `longjmp`, `jmp r8`/`jmp r10` in two runtime helpers. None is
  a missed table.
- 78 heuristic tables: 45 `switch` on a `signed char` field read with `movsx` and no check (an
  enum whose values the compiler trusted: `default: NOT_REACHED()`), 10 indexed by an argument
  without a check, 11 in `memcpy`/`memset` (computed from sizes), the rest guards in blocks the
  chain does not reach. The heuristic marks them (`bound_proven = false`).
- `int3` after a call of a function declared noreturn: 13,491 call sites of 308 callees
  (`_invalid_parameter_noinfo_noreturn` 7,630, `_CxxThrowException` 1,017, OpenTTD's
  `FatalErrorI` 625, `std::_Xlength_error` …); for 251 callees every call site has it. Not used
  as evidence: MSVC emits it after calls of `[[noreturn]]`/`__declspec(noreturn)` functions, but
  nothing documents it, and a hand-written function ending in a returning call followed by
  padding would match. What is proven instead comes from the bodies (DISCOVERY.md, "noreturn":
  `RaiseException` with the noncontinuable flag and `TerminateProcess` of the current process
  never return, so the statically linked `_CxxThrowException` and `_invoke_watson` do not, nor
  what ends in them): 687 functions of OpenTTD instead of 19, and 11,722 of these 13,499 sites
  end their block at the call. MSVC lays the cold blocks of a function one after the other,
  each a call of such a function, with one `int3` after the last: until the proof the text ran
  them together (`sub_140a14a3c(...); sub_140a25cd0(); sub_140a14a3c(...); __trap`), and a
  function whose last block was reached that way returned with its callee-saved registers
  unrestored, which made them outputs of its calls. The rest (1,777 sites) ends in the C
  runtime's `abort`, whose `_exit(3)` is `common_exit(3, 2, 0)`: a body that returns for other
  arguments.

## fd-x86

- `LiftOptions::through_rax`: a call or tail call of a function that is only `jmp rax` is lifted
  as a call through `rax` (the same transfer: the stub pushes nothing). The 882 CFG dispatch calls
  print as calls through the vtable slot they load.
- Unlifted (31 → 23, all runtime code): x87 in `fmod` and `setjmp`/`longjmp` (`fld fstp fprem
  fnstsw fnclex fldcw fnstcw`), `pcmpistri` (`strspn`), `vpermd` (AVX2 `memcpy`), `rdsspq`
  (`longjmp`'s shadow-stack check). The 8 `pushfq` and 4 `int` were jump-table bytes decoded as
  code by two false functions, now gone. `int 0x29` (`__fastfail`) ends its block as
  `trap.abort`.

## fd-analysis and fd-pipeline

- **Stack protector.** `mov rax, [__security_cookie]; xor rax, rsp; mov [rsp+N], rax` …
  `mov rcx, [rsp+N]; xor rcx, rsp; call __security_check_cookie`. The check is statically linked
  and unnamed: a function whose first instruction is `cmp rcx, [SecurityCookie]` (the load
  configuration's cookie) is it. The stack stage removes the protector under P9, and every call of
  it is lifted with the helper's effect (reads `rcx`; clobbers `rcx` and the flags), not with its
  summary, whose failing path ends in `TerminateProcess` and so "writes `rax`". OpenTTD: 3,831
  functions load the cookie; 3,726 protectors are removed; 103 stay because the cookie slot's
  address is also the end of a frame array, which escapes.
- **`__chkstk`** (`mov eax, N; call __chkstk; sub rsp, rax`): its body saves and restores `r10`
  and `r11` and never writes `rax`, so its own summary preserves `rax` and the frame is a
  constant; all 78 callers have a proven frame. `__GSHandlerCheck*` are handlers: no code calls
  them.
- **Funclets.** A catch funclet starts `mov [rsp+10h], rdx; push rbp; sub rsp, 20h; mov rbp, rdx`
  and reads and writes the parent's frame through `rbp`: `rdx` is the parent's establisher frame
  (its `rsp` after the prologue, or the frame register minus its offset when the parent has one).
  Those accesses are not derived from the funclet's stack pointer, so the stack stage never
  takes them for the funclet's own slots: they stay memory accesses through a pointer parameter,
  and the type stage describes them as a structure, which is the parent's frame layout. The header
  says `funclet: catch block of sub_X; the exception handler calls it with that function's frame
  in rdx`. A catch funclet returns the continuation address (FH4 with continuations in the
  metadata: an index, printed `return 0`). **Recommendation** for printing funclets inside their
  parent: map establisher-frame offsets to the parent's `entry_sp` offsets with the parent's unwind
  codes (the fixed frame size, or the frame register's offset), name them as the parent's locals,
  and print each catch funclet as a `catch` block at the try region the IP-to-state map gives;
  that needs the continuations as exceptional edges in `FuncGraph` (DISCOVERY.md, known misses).
- **Thunks.** `thunk to sub_X, this-adjust +0x50`, `thunk: jumps to X`, `vcall thunk: jumps to slot
  N`; OpenTTD 837 jump, 86 adjustor, 203 `vcall` thunks.
- **Calling conventions.** No LTCG in this build (`INTERPROCEDURAL_OPTIMIZATION` only for
  `Release`), so no custom conventions are expected, and none was found. The export has 6,386
  `__clobbered_*` reads in 1,942 functions (`rdx` 2,193, `r8` 2,034, `r9` 1,620, `rcx` 419): all
  read in the samples are the upper bits of an argument register written with a byte move (`mov
  dl, 1` after a call clobbered `rdx`), passed to a callee that reads only the low byte; MSVC
  writes `bool`/`char` arguments that way, gcc with `mov edx`. Not wrong (the bits are really
  there) but noise: printing an argument at the callee's proven parameter width would remove it.
  Structures by value go by hidden reference (ordinary pointer arguments); `__vectorcall` does not
  occur in this image.

### Interfaces on MSVC code (measured against three PDBs)

What MSVC's code generation changes for the interface stage, each with its rule and its test
(`crates/fd-pipeline/tests/msvc_sigs.rs`, a hand-written fixture in MSVC's shapes); the numbers
are in INTERFACE.md sections 2, 3 and 5:

- **Frames.** `push`es, then `mov rbp, rsp` (or `lea rbp, [rsp-N]`): the frame pointer is the
  address of the last register pushed, and it reaches every callee whose summary reads `rbp`.
  That is no escape of the save slot (STACK.md section 3, rule 5), and a register reloaded from
  a save slot the analysis could not follow is preserved by premise (INTERFACE.md section 2):
  callee-saved registers are no longer outputs of calls.
- **Results.** MSVC without link-time code generation keeps a result nobody reads and leaves
  scratch values and callees' results in `rax` of `void` functions; `jmp` ends most small
  functions. A result must be *set for the caller* or read by one (INTERFACE.md section 3).
- **Variadic functions.** All four registers are homed and `va_start` takes the address after
  the last fixed home slot (INTERFACE.md section 3, "Variadic definitions").
- **Tail calls with stack arguments.** The jumping function writes the outgoing arguments into
  its own incoming slots (STACK.md section 5).
- **Lost parameters and arguments.** A function that only hands an argument on (to a virtual
  call, through a table) reads no register in its own code, and what MSVC's callers hold in the
  argument registers is evidence that gcc's is not (the compiler compiles each function for
  callers it cannot see): stack arguments prove the four register positions, the passed-on
  parameters count every value the callers made, a tail call passes the function's parameters,
  a virtual call takes the registers set for it (INTERFACE.md section 3).
- **Virtual slots.** The implementations of a slot have one return type: one proven `void`
  makes the slot `void`, one that prints its value makes the others print theirs (INTERFACE.md
  section 5).
- **Link-time code generation** (OpenRCT2). Premise P1 is about callees *without* a summary;
  a direct callee is described by its body, so a callee LTCG knows not to change `rdx` or `r8`
  is handled like gcc's IPA-RA (ARCHITECTURE.md lesson 5). What LTCG changes beyond that is the
  interface itself: a parameter the callee does not read is not passed (the PDB prototype still
  lists it), and internal functions may take arguments in other registers. The first shows as
  "fewer" parameters and arguments than the prototype on both tools; the second as an input
  named after its register (`uint64_t r10; // = r10 at entry`), never as an invented argument.
  Not measured separately.

## fd-data

- MSVC RTTI (`??_R4` complete object locators): 1,172 tables, 1,158 with a class name (1,154 also
  installed by code). Ten checked against the source by their slot count: `Window` 48 (every
  `*Window`), `Vehicle` 23, `ChunkHandler` 5, `PoolBase` 2 (every `Pool<…>`), `ScopeResolver` 5,
  `ResolverObject` 5, `TextfileWindow` 51 (48 + 3), `BaseStation` 8, `NewGRFScanCallback` 2,
  `BasePersistentStorageArray` 2: all equal.
- Itanium's `layout` evidence is ignored in an image with MSVC tables: it had made 325 MSVC
  initializer arrays and pointer tables "vtables".
- Strings: 7,298 UTF-8 and 67 UTF-16 referenced (`u"Software\\Microsoft\\DirectMusic"`).
- Constants: `__real@…`/`__xmm@…` live in `.rdata` and fold like any read-only constant.

## fd-classes without RTTI (`/GR-`)

Commercial games are often built `/GR-`: no complete object locator in front of the vftables,
no type descriptors, no symbols, and the vftables of a translation unit back to back in
`.rdata`. The class model then takes its tables from the code that installs them (CLASSES.md
section 4): `lea rax, [rip+vftable]; mov [rcx], rax` in a constructor or destructor, at an
allocation site after `operator new`, at `[rcx+k]` for a secondary vftable whose entries hold an
adjustor thunk (`sub rcx, k; jmp`); the runs of function pointers are split where the code
refers to the next table. The ABI without RTTI is MSVC's when the image's exception handling is
FH3/FH4 data, it imports or exports `??`-decorated names or the C++ runtime (`_purecall`,
`_CxxThrowException`), or Microsoft's linker wrote it (the `Rich` record between the DOS stub and
the PE header; mingw's GNU ld writes none): destructor slots are then the scalar deleting
destructors (slot functions that free `this`), and a secondary table's override is entered with
`this` at the subobject.

Measured by ignoring OpenTTD's RTTI (`--no-class-metadata`): 1,145 of its 1,158 vftables found
(none wrong, 1,144 of the right length; 24 of 33 secondary tables, all at the right offset), the
13 others `std::basic_iostream`'s virtual-base vftables and secondaries without thunks; 562
base edges (the same inference on the RTTI's class identities: 395 of them RTTI edges, all but
one a true ancestry; CLASSES.md section 5); 1,121 classes, 6,760 functions
named, 4,804 with a typed `this` (7,208 and 5,863 with RTTI). In an image with RTTI the locator
word ends each table; without it, 5 of the 1,145 tables would run into a next table no code
refers to. One real `/GR-` image was found (not in the corpus): `ninja.exe` 1.12.1 (the official
win64 release, MSVC, `/GR-` per its `CMakeLists.txt`; 570 KB): its static C++ runtime has RTTI
for 25 `std` classes, its own classes none; the code evidence gives 10 tables and 4 edges for
them (`CommandRunner` with its two runners, `Status` with `StatusPrinter`, by slot counts and
sizes against the source). The hand-built image of `fd-classes/tests/msvc.rs` is built both ways
(`build_image_with(false)`): its three classes, the secondary table at `+8`, the two edges, the
scalar deleting destructors and `Derived`'s 24-byte size come out of the code alone.

## The `msvc/` inputs: what they found

The six executables with their PDBs ([MSVC-GROUND-TRUTH.md](../MSVC-GROUND-TRUTH.md)) are part of
the routine check (`selfcheck_all.sh`, without the PDBs). What they showed, and what changed:

- **Discovery** (DISCOVERY.md, *Function boundaries* and *MSVC functions against their PDBs*): a
  leaf reached only by a tail jump was a block of its jumper (OpenTTD 195 such functions, obs64
  81, most of them destructors that unwind funclets jump to); it is now a function when the jump
  leaves at depth 0 for an aligned address behind `int3` fill (*tail targets*). A function
  compiled for hot patching starts with `66 90`, which the gap scan took for padding. A matching
  PDB's functions are now seeds (`Source::Debug`): every PDB function of the six is found at its
  entry with the PDB, and 112,501 of OpenTTD's 112,530 without it (112,317 before).
- **Stack depth**: `lea r11, [rsp+n] … mov rsp, r11` is followed within a block, so jumps after
  that epilogue are classified (rule D1).
- **Indirect jumps** (`discover_stats`, no PDB; table-fed / other, before → after): OpenTTD 3 / 8
  → 3 / 6, OpenRCT2 2 / 78 → 2 / 3, GZDoom 3 / 2 → 3 / 0, SumatraPDF 160 / 131 → 160 / 118, obs64
  0 / 25 → 0 / 0, obs-browser-page 0 / 0. What was compiled code and is now resolved: tail calls
  through a function pointer that a call returned (`GetProcAddress`, OpenRCT2's track paint
  lookup), through entry `++i` of a pointer array in an object (SDL's audio converters, 70 in
  OpenRCT2), and after the `r11` epilogue (SumatraPDF's brotli); image-relative switches whose
  image base register the forward register analysis loses (obs64 21: `lea r9, [__ImageBase]`
  before a parser loop; recovered as heuristic tables, the register assumed to hold the image
  base). What remains is hand-written assembly (SumatraPDF's dav1d and libjpeg-turbo SIMD code:
  168 jumps through tables of offsets relative to their own address that start before their
  first valid entry, 92 returns through `r10` after an internal `call`, 18 others), `longjmp`,
  OpenRCT2's two function pointers moved out of an SSE-copied structure (`psrldq xmm1, 8; movq
  rax, xmm1; jmp rax`) and its two-level switches of the C++ runtime's `UnDecorator`, whose
  index no guard on the chain bounds; and OpenTTD's 9 of *fd-discover* above (its two `jmp rax`
  after the `r11` epilogue are tail calls now).
- **Checks that failed** (each fixed, with a test): the frame checker compared a run in which an
  out-of-bounds store on random inputs landed on a saved-register slot before the save (brotli in
  OpenRCT2; such runs are now excluded like those where the stack protector fires, STACK.md
  section 9); the emitter decided stack parameters in one pass, so a 16-byte load could read past
  an 8-byte parameter (dav1d; EMIT.md section 6, now also checked on every printed text); the
  summary check took a copy of a register's byte that is overwritten before any use for a read of
  the register (obs64's `movzx ebx, r9b` of an empty lambda; INTERFACE.md section 6).
- **Control Flow Guard's dispatch through a register** (`mov rdx, [__guard_dispatch_icall_fptr];
  call rdx`, the target in `rax`): discovery now resolves a call or jump through the load
  configuration's check and dispatch slots (`Image::guard_slots`), in the register form too, to
  the function the file holds there, which the lifter makes a call through `rax`. Before, the
  call was indirect, the simplifier folded its target to the `jmp rax` stub, and the text was
  `sub_140a9a940(v1, sub_140a9a940)`: the function really called (the destructor in `r9` of
  `` `eh vector destructor iterator' ``) in no statement, and the iterator's fourth parameter
  missing at its 443 call sites in OpenTTD (151 in GZDoom). Register-form call sites: OpenTTD 3,
  GZDoom 5, SumatraPDF 2, obs64 2, obs-browser-page 1, OpenRCT2 0; the memory form `call [slot]`
  (838 in OpenTTD) was already resolved, its slot being read-only.
- **Gap candidates with `add [rdx], al`** (`00 02`) behind function fill are no longer rejected
  as data (libpng's `png_do_read_intrapixel`).
- **Vtables read past their end**: an array of function pointers right behind a vftable
  (`FMaterial`, `HouseResolverObject`, `ThreadProxy`; DATA.md, CLASSES.md section 2).
- **Measured with `scripts/bench/msvc_measure.py`** (no PDB; OpenTTD / GZDoom / OpenRCT2, before
  → after this work): own PDB functions without text 88 / 45 / 24 → 5 / 8 / 6 (std 100 / 23 / 47 →
  9 / 2 / 6, third-party 10 / 38 / 34 → 0 / 1 / 2, crt 10 / 6 / 27 → 8 / 3 / 2, cxx 5 / 11 / 9 →
  3 / 9 / 1); starts inside a PDB function that are none 45 / 0 / 30 → 30 / 0 / 21 (GZDoom's 1,032
  starts in code without records → 1,033); classes with more slots than the PDB 1 / 16 / 2 → 0 /
  14 / 1 (GZDoom's 14 those where the PDB's vtable shape is lower than the table); own free
  functions put in a class 8 / 95 / 18 → 5 / 1 / 18 (OpenRCT2's: catch funclets put in their
  parent's class and LTCG-folded bodies, not tables).
- **PDB matching**: by GUID and the DBI stream's age (NAMES.md section 4), so the symbol server's
  PDBs of Microsoft's own DLLs are read; GUIDs print as Windows writes them.

## What a second MSVC binary would confirm

Six MSVC executables with their PDBs are now in the corpus (`msvc/`, measured in
[MSVC-GROUND-TRUTH.md](../MSVC-GROUND-TRUTH.md)): OpenTTD 14.1 itself with its PDB, and builds
with `/OPT:REF,ICF`, LTCG, `/MD`, VS 2019 and `/GR-`. The points below are not yet re-measured on
them.

An image linked with `/OPT:REF,ICF` (most commercial builds): far fewer unreferenced functions,
and ICF-folded functions called under many roles; LTCG (`/GL`): custom register conventions,
which the summaries are computed for but which this image cannot test; an image that imports
`VCRUNTIME140(_1).dll` (named handlers, `__C_specific_handler` by name) and one with real CFG
(`GUARD_CF`, a guard function table, `__guard_dispatch_icall_fptr` patched by the loader: the
file still holds `_guard_dispatch_icall_nop`, and the patched dispatch also ends in `jmp rax`, so a
call through `rax` stays the right reading, but this is untested); FH3-only code (VS 2017); `__vectorcall`
game code; the `int3`-after-noreturn habit on another code base before using it as evidence; and
a large `/GR-` game (vftables back to back, ICF-folded destructors) for the class model's code
evidence.
