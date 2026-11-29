# Reading the output

fast-decomp prints each function as C. The text is meant to be read, not compiled, but it is
written in a well-defined dialect: C as gcc compiles it for x86-64 with `-fwrapv
-fno-strict-aliasing`, plus the types and helpers of `fd_prelude.h`, which every export
contains. This page goes through what you will see, with examples from real outputs.

Three words come back throughout:

- **proven**: derived from the machine code alone, under the [premises](validity.md);
- **likely**: a heuristic. It is always marked (`/* likely */`, `// likely: ...`, `(likely)` in
  a header) and only affects names and types, never what the text computes;
- **asserted**: stated by your [project](projects.md) (a name, a prototype, a type).

## The function header

Every function starts with a comment. From the Lua 5.4 interpreter (`lua-gcc-O2`):

<!-- output-corpus: fast-decomp decompile "$FD_CORPUS/bin/lua-gcc-O2" --function block -->
```c
/* block @ 0x21290
 * 159 bytes, 9 blocks, 47 instructions; found by Symbol (High confidence); state ok
 * calls:
 *   0x21305 leaveblock
 *   0x21323 statement
 *   0x21333 statement
 * structure: 4 ifs, 0 switches, 1 loops, 0 gotos, 0 labels
 * premises: P4/P8(a) calls keep the frame; P8(b) saved-register slots are private
 * interface:
 *   signature: void block(i64 a0@rdi)  [parameters at least these (code the analysis does not follow may also read rcx, rsi, r8, r9, xmm2, xmm3, xmm4, xmm5, xmm6, xmm7); result likely, forwarded from a callee, rax holds a value at every return that nothing sets for a caller and no known caller reads]
 *   summary: reads {rcx, rsi, rdi, r8, r9, xmm2, xmm3, xmm4, xmm5, xmm6, xmm7}; writes {rax, rdx, xmm0, xmm1, ymm0h, ymm1h, fpr0, fpr1, fpr2, fpr3, fpr4, fpr5, fpr6, fpr7, fpsw, fptw}; preserves {}
 * body: C (types and helpers: fd_prelude.h)
 * structure group: struct s_c860_0 (likely: the first parameter of 37 functions, structs.tsv)
 */
```

| Line | Meaning |
| --- | --- |
| `block @ 0x21290` | the name (demangled) and the entry address |
| `found by Symbol (High confidence)` | how discovery found the entry: a symbol, an unwind record (`UnwindHint`), a call target, a scan of code nobody references (lower confidence) |
| `state ok` | `ok`; `likely-withdrawn` (a likely result or argument list would have left a computation out: it was taken back, the warning says which; the text is complete but noisier); `internal-error` (a bug: the text is a fallback, the reason follows); `verify-failed` (only under `--verify`); `size-cutoff` |
| `calls:`, `tail calls:` | every call site with its target; `(indirect)` when the target is computed, `(import)` for a library function |
| `structure:` | how the control flow was printed: `if`s, `switch`es, loops, and the `goto`s and labels left |
| `premises:` | the [premises](validity.md#the-premises) this function's text relies on beyond the always-assumed ones |
| `signature:` | parameters and result with their registers (`a0@rdi`) and the evidence for each part: `proven`, `likely` and why. `parameters proven` means the list is complete: every parameter is read and the function reads no other argument register. `parameters at least these (an indirect call may also read rcx, r8, r9, ...)` means the function hands further argument registers on, untouched, to code whose parameters are not known: the list is what its own code proves, and more may be parameters. `result likely, rax holds a value at every return that nothing sets for a caller and no known caller reads`: the text prints `void` although the register is not empty at the returns (a callee's result, a value the function uses for something else); a caller that read it would make it the result. `, ...` after the parameters: the function saves its argument registers for a `va_list` |
| `summary:` | registers the function reads, writes, and provably preserves, as its callers see it |

Other lines appear when they apply: `name:` (where the name comes from, and the C identifier when
it differs; `(library signature, likely: MSVC 14.38 libcmt)` for a statically linked library
function recognised by its code, followed by `library signature:` and the evidence: `code`,
`code and calls, round N` when the names of the functions it calls agree too, or `code; its calls
not checked`; [LIBID.md](../internals/LIBID.md)), `library prototype (fd-libdata, likely):` (the
C declaration of a recognised function's name, and whether its types go to the calls: only
when its parameters are those the code reads; the function's own parameters are always its
code's), `library candidates (likely; the code of each):`
(a function without a name whose code is that of each of these library functions: at most four,
none of them chosen), `debug info (pdb):` (the prototype the debug information gives), `source (likely, ...)`
(the source file and lines its error messages name), `class:` (its role in a C++ class: a
virtual slot, a constructor or destructor candidate), `strings:` and `globals:` it uses,
`asserted (project):` (what your project states about it), diagnostics, `structure group:`
(the functions that share the structure of its first parameter, below) and `virtual caller
(likely):` (call sites that may reach it through a vtable).

## Names in the text

| Form | What it is |
| --- | --- |
| `a1`, `a2` | parameters, in order; a register name (`rdi`) for an input that is not a parameter |
| `v1`, `v2` | values the function computes, numbered in order of appearance |
| `local_30` | a stack object 0x30 bytes below the stack pointer at entry; `stack_arg_8` above it (in the caller's frame) |
| `a8` declared `uint8_t` | a parameter passed on the stack, declared as wide as the function reads it; a narrower read of it is a part of its value (`(uint8_t)a8`), its address `&a8` |
| `sub_1423902c0` | a function without a name, by address |
| `g_145814ca0` | a global without a name, by address (also bytes that happen to be printable but that the function reads as a table: wider than a character, or with a scaled index) |
| `"text"`, `u"text"` | a string literal: a run of text in read-only data that the function passes, stores, compares or reads as characters |
| `Control__get_combined_minimum_size` | the C identifier of `Control::get_combined_minimum_size` (`::` becomes `__`); a name C reserves or that is already taken gets `_` or `_2` |
| `s_36fd0_0` | a structure recovered from one function's accesses (from the function at `0x36fd0`); renamed when your project anchors it |
| `f0x18_32` | a field: its offset (`0x18`) and width in bits (`32`; `f0x20_f64` when it holds a double) |

## Types

Integers print as `uint8_t` ... `uint64_t`, `uint128_t` (signed `int*_t` when every use is
signed), `float` and `double` for floating-point values, `bool` for one bit, `v128_t`/`uint128_t`
for SSE vector registers, `void *` or `struct s_… *` for pointers (a pointer whose structure is
unknown and that the code mostly treats as a number is declared `uint64_t`). Memory is read
through types of alignment 1 (`*(uint32_u *)p`, `uint64_u`, `double_u`, `ptr_u` for a pointer
read or written as such, ...) because machine code may use any address. Arithmetic is modular on
the printed type: `(uint32_t)(a3 + v1)` is exactly the 32-bit sum the processor computed. C's
own conversions are not spelled out: `v4 = a1->f0x34_16;` widens a 16-bit field into a 32-bit
variable, `v3 + a2` adds a `uint32_t a2` to a `uint64_t v3` as C does (by value), and
`*(ptr_u *)a1 = v2;` stores a pointer.

Addresses are byte arithmetic on pointers, as GNU C does it on `void *`: `*(uint8_t *)(a1 + v1)`
reads the byte `v1` bytes after `a1`, `(void *)v3 + 24` is 24 bytes after the structure `v3`
points to, and a table of the image the code indexes is a byte array named after its address
(`*(uint64_u *)(g_eb920 + v3 * 8)`). A global printed without `&` in an address expression
(`*(uint8_t *)(g_eb692 + v6 * 3)`, the byte `v6 * 3` bytes into the table at `0xeb692`) is always
such an array: an export's `globals.h` declares it `const uint8_t g_eb692[]`, so its name is its
address. A global printed with `&` is its address whatever its declaration (`&g_eb690`, and
`*(uint32_u *)&g_113180` for one declared `uint32_t g_113180`, read at its one width). The
header's `globals:` line gives each global's accesses (`0xeb692 g_eb692 read|addr|indexed 1`);
`decompile` of one function does not print `globals.h`'s declarations. Comparisons of
two addresses (`<`, `>=`) are written on integers. A store of two halves the code builds in one
register (two scalars put in an SSE register, a 16-byte constant) prints as two stores, so the
two fields it writes show.

Structures are `__attribute__((packed))`, with explicit padding and a `_Static_assert` of their
size, so their offsets are exactly the ones the code uses:

<!-- run: cc -O2 -o demo crates/fd-cli/tests/project_fixture.c -->
<!-- output: fast-decomp decompile demo --function list_sum -->
```c
struct s_12c0_0 { /* likely: the fields this function accesses */
    uint32_t f0x0_32;
    uint8_t _pad_0x4[4];
    uint64_t f0x8_64; /* struct s_12c0_0 * */
} __attribute__((packed));
_Static_assert(sizeof(struct s_12c0_0) == 16, "");
```

A field that holds a pointer says to what in a comment; a field read both as an integer and as a
float is a `union`. A function declares only the structures it uses; an export's `types.h`
merges them over the whole program (the structures that flow between functions become one), and
a function's text then points there:

<!-- output-big: echo '{"id":1,"op":"decompile","address":"0x142563820","facts":false}' | fast-decomp serve "$FD_CORPUS/big/godot-win64.exe" 2>/dev/null | python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["result"]["text"])' -->
```c
struct Control; /* likely: a class, its layout is in types.h; fields used here: f0x2d5_8, f0x578_64, f0x580_8, f0x5a4_64 */
```

## Markers: what is not proven is visible

Nothing that is not understood is left out. Each of these marks a place where the code does
something the analysis did not model or could not decide:

| Marker | Meaning | What to do |
| --- | --- | --- |
| `__unknown("unlifted fld", /*fpr0*/ v1, ..., /*out fpr0*/ &v2)` | an instruction without semantics (x87, MMX, AVX-512, rare system instructions): the arguments are the registers it reads, the `/*out ...*/` ones those it may write | read the instruction (`disasm`); the effect is bounded: nothing outside the listed registers and, when it says `mem=rw`, memory changes |
| `__clobbered_rsi` | the value a call left in a register the calling convention lets it destroy; the code reads it anyway | usually a parameter the callee does not take or a value the compiler knew to be dead; a callee with a custom convention also shows up this way (premise P1) |
| `__indirect_jump(target, ...)` | a jump through a computed address whose targets could not be proven (not a recognised switch) | the function ends there in the text; `disasm` shows the code after it |
| `__undef64()` | a value nothing defines (an architecturally undefined result, a register read before any write) | |
| `__noarg` | a position of a call's argument list where nothing is passed: a parameter (in a register or on the stack) the callee's own code does not read (below one it reads, or before a stack parameter), which the call does not set, or a register that holds only what an earlier call left there | nothing: the same name at every such position, never a variable of the function |
| `__unset(stack_8)` | a stack argument of a call that no store of the function writes (the callee reads a position its caller never sets) | read the instructions before the call (`disasm`) |
| `__trap("ud")`, `if (c) __trap("de");` | an instruction that faults (`ud2`, `int3`), or a division that faults on a zero divisor | |
| `/* does not return */` | after a call to a function proven not to return (`abort`, `exit`, error reporters) | |
| `/* likely */` after a call | the argument list is a guess: the callee's parameters are not proven at this call (an indirect or virtual call, a callee in the same call cycle, or a callee whose list is "at least these": the arguments after its parameters are the registers this call sets for it). A callee in the same call cycle prints the parameters its own code reads, from its summary, once that is known (in a whole-program run) | check the callee |
| `// likely: the result (heuristic)` | under the address line: which parts of the signature and declarations are heuristic | |

An example from the mingw runtime of `m-pe-O2.exe`, which uses x87 floating point:

<!-- output-corpus: fast-decomp decompile "$FD_CORPUS/small/m-pe-O2.exe" --address 0x1400207d0 -->
```c
__unknown("unlifted fldz", /*fpr0*/ fpr0, /*fpr1*/ fpr1, ..., /*out fpr0*/ &v17);
```

and from Lua's parser, where `block` and `statement` call each other: the call was analysed
without `statement`'s summary (premise P1: it may read every argument register), and the text
shows the one parameter `statement`'s own code reads, still marked as a guess (a `--no-demand`
run, which has no second pass, prints the registers `block` prepared: `statement(a1, rsi, v7)`):

<!-- output-corpus: fast-decomp decompile "$FD_CORPUS/bin/lua-gcc-O2" --function block -->
```c
    continue_21323:
        statement(a1) /* likely */;
```

## Calls

A direct call prints with the arguments the callee's own code reads (`proven`), or those of its
library prototype (`memcpy(dst, src, n)`). An indirect call prints the registers the caller
prepared for it, in the ABI's order and without a gap, marked `/* likely */`: the list ends at the
last register set for the call that is not part of the call itself (the vtable the target is
loaded from, a value an earlier argument register holds too). A call of a function in the
caller's own call cycle prints that function's parameters once its summary is known, also marked.
A position the callee does not read prints `__noarg`. A stack argument is the value stored
there for the call, wherever the store is (`f(a, b, c, d, v5)` after `v5` was stored before a
test); where different paths store different values, or a jump hands on the function's own
incoming argument, it is the slot's variable at the call (`if (c) local_20 = x; else local_20 = y;
f(a, b, c, d, local_20)`, `return g(a1, a2, a3, a4, a5);`). Results in other registers than `rax`
come back through `/*out xmm0*/ &v34` arguments, printed only where the text reads them. A tail
call is `return f(...);`, or `f(...); return;` in a `void` function.

A constant passed in a floating-point argument register prints as a floating-point literal
(`f(a1, 1.0f)`, `g(64.0)`), with exactly the constant's bits; a NaN, which has no literal, is
`as_f64(0x7ff8000000000123)`.

An argument the code wrote only in part (MSVC's `mov r9b, 1` for a `bool`) prints as that part,
`f(.., 1)`, where the callee reads no more of the register: proven by its summary, or likely by
its own parameter's width (a callee that passes the register on to code nothing is known about)
or, for a guessed list, by what the call site wrote. Where the callee reads the whole register
the text keeps the other bits: `(__clobbered_r9 & 0xffffffffffffff00) | 1` (what an earlier call
left there, really passed).

## C++ classes and virtual calls

For C++ programs the class model (from RTTI, vtables and constructor code) names methods
(`Control::get_combined_minimum_size`, or `Window::vf12` for slot 12 when only the vtable knows
it), types `this`, and gives every class one layout in `types.h` that contains its bases'
fields. A virtual call whose object's class is known prints through the class:

<!-- output-big: echo '{"id":1,"op":"decompile","address":"0x142563820","facts":false}' | fast-decomp serve "$FD_CORPUS/big/godot-win64.exe" 2>/dev/null | python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["result"]["text"])' -->
```c
v1 = this->vt->vf90_get_minimum_size(this) /* likely */;
```

Otherwise it prints generically: slot 3 of the vtable of the object at `v32`.

<!-- output-corpus: fast-decomp decompile "$FD_CORPUS/small/cpp-gcc-O2" --function main -->
```c
v33 = VCALL(v32, 3)(v32) /* likely */;
```

A function no vtable holds can still be a method. When every caller passes an object of one
class as the first argument and the function uses what only that class has, the header says
` * class: Vehicle (likely: every caller passes an object of the class as the first argument,
used as the class's own: a non-virtual method of it, or a function taking one)`, the parameter
is `struct Vehicle *this`, and the function is listed as `Vehicle::sub_1407bdee0` in the
`demangled` column of `index.tsv`; its identifier stays `sub_1407bdee0`. A free function that
takes the class first looks the same in the machine code, hence "or a function taking one".

A class without a virtual table has no name in the image, and nothing to anchor its methods
to but the object they work on. A function whose first parameter is a recovered structure
that other functions share says so in its header:
` * structure group: struct s_1400e4cc0_0 (likely: the first parameter of 17 functions, structs.tsv)`.
The group's name is a structure name of `types.h` (the merged structure's, or one `types.h`
defines as it: the parameter in the text keeps the function's own name for it, and `types.h`
says which structure that is). `; of this one by the objects its callers pass` marks a
function whose own parameter has no structure (it reads one word, or only passes the pointer
on) and whose callers all pass objects of the group; `; constructor-like: it only stores to
the structure and returns it` a function that initialises the structure. `structs.tsv` lists
every group with its functions: the methods of a plain class, or the functions of a C module
around one `struct`. A group is `likely`: functions of a class and of a class it starts with
(a base, a first member) can be in one group, and identical code that the linker folded
belongs to every class it was written for.

A variable that holds objects of several classes on different paths (a factory's result) is
declared with their common base, `struct Wiper *v1`, or with no structure when the classes are
unrelated; members the function has no view of through the base print by offset. A class's
layout in `types.h` ends at the class's size when it is known: an access beyond it through a
pointer to the class prints by offset (`*(uint64_u *)((void *)this + 88)`), because the object
is then of a derived class the type does not name.

`VCALL(p, k)` and `VTCALL(t, k)` are defined in `fd_prelude.h`: `VCALL(p, k)` is the function
pointer in slot `k` of the vtable whose address is the first 8 bytes of the object at `p`,
`((fn_t)*(uint64_u *)(*(uint64_u *)(p) + 8 * (k)))`; `VTCALL(t, k)` the one in slot `k` of the
vtable at `t` itself, `((fn_t)*(uint64_u *)((char *)(t) + 8 * (k)))`. The call's arguments follow,
the object first when the code passes it. `fast-decomp xrefs BIN --function Control::vf35`
lists the virtual call sites that may reach a method; `classes --tree` and `class --name`
describe the hierarchy.

## Control flow, labels and `goto`

Structuring prints `if`/`else`, `while`, `do`/`while`, `for (;;)`, `switch` and `break` /
`continue`. When the control flow has no such form (often after compiler optimisations that
duplicate or thread code), a `goto` remains, with a label named after the address of its block (Lua's `luaH_resize`):

<!-- output-corpus: fast-decomp decompile "$FD_CORPUS/bin/lua-gcc-O2" --function luaH_resize -->
```c
            if (v38 == (uint64_t)v37) goto L_b10;
...
L_b10:
```

`continue_21323:` and `break_...:` labels mark a `continue` or `break` that C cannot write
directly (out of a nested loop). The header counts gotos and labels. Optimised code from large
programs keeps more of them: see [STATUS.md](../STATUS.md) for the counts per corpus binary.

**Shared exits.** An exit that is a bare `return x;`, or one statement and the return, is
repeated where each path leaves (`if (c) return 0;`). A longer cleanup, or one that tests, is
printed once, usually at the end of the function, and the other exits jump to it, as a source's
`goto cleanup;` does (SQLite's `sqlite3Vacuum`):

```c
        if (v1 == NULL) goto L_b8;
...
L_b8:
    if (a3 != NULL) {
        sub_1f060(a1->f0x0_64, a3);
    }
    return;
```

A jump alone in an `if` takes one line (`if (c) break;`), and an `if` whose arm ends in a jump has
no `else`: the code after it is the other way.

**Loops** print as `while (c)` when the test comes first, `do { } while (c);` when it comes last
(the step of a counter in front of the test: `v3 = v3 + 1; } while (v3 != 5);`), a test the
compiler moved behind a guard as `while` again, `for (init; c; step)` for a short step, and
`for (;;)` with `break`s otherwise.

## The index files of an export

Tab-separated, a header line first, `-` for an empty field, addresses as `0x...`, functions by
their C identifier. From the export of the demo program of [getting started](getting-started.md):

<!-- run: fast-decomp export demo --out demo-decomp -->
<!-- output: head -1 demo-decomp/index.tsv; grep -P '\tlist_sum\t' demo-decomp/index.tsv -->
```
address	size	name	state	file	c_name	demangled	short	source	source_file	source_lines	other_files
0x12c0	29	list_sum	ok	functions/0/12c0_list_sum.c	list_sum	list_sum	list_sum	symbol	-	-	-
```

`strings.tsv` lists every string with the functions that use it (`referenced no` for text found
by scanning that no code addresses directly), `globals.tsv` every global with its access widths
and users, `xrefs.tsv` every reference from a function (`read`, `write`, `addr`, `call`, `tail`,
`vcall`), `vtables.tsv`, `classes.tsv` and `methods.tsv` the C++ class model, `structs.tsv` the
groups of functions that share the structure of their first parameter, `diagnostics.tsv`
what each stage could not do. [The command reference](../reference/CLI.md#data-files) gives
every column. They are made for `grep`: `grep -P '\t"invalid header' strings.tsv` finds a
message and the functions printing it.
