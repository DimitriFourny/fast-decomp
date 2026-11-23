# fast-decomp

A static decompiler in Rust, built to decompile whole programs the size of a game quickly, so that they
can be read and modded. It continues [open-decomp](https://github.com/DimitriFourny/open-decomp) with
two priorities, in this order: the output is **valid** (it never states what the machine code does not
do), and the tool is **fast** (whole-program, parallel, no cache needed).

- [Design](docs/DESIGN.md): goals, architecture, crate contracts, premises, validity checks.
- [Status](docs/STATUS.md): what the pipeline does on the test corpus, measured. [Performance](docs/PERF.md):
  where the time goes.
- [Command line](docs/CLI.md): every command and option.
- [C++ classes](docs/CLASSES.md): the class model, its accuracy, its API.

```sh
cargo build --release            # target/release/fast-decomp
cargo test                       # FD_CORPUS=<corpus dir> also runs the corpus tests
```

## What it does

x86-64 ELF and PE images (gcc, clang, mingw and MSVC builds): function discovery (symbols, unwind
records, call targets, jump tables, `noreturn`, cold parts, MSVC funclets and thunks), lifting to an IR
with exact flag semantics, SSA and simplification, stack frames, function interfaces (parameters, call
arguments and results from callee summaries and library prototypes), types (pointers, floats,
signedness) and structures merged over the whole program (`types.h`), control-flow structuring, and
C text. Names come from symbols, PDB and DWARF debug information, demangled (Itanium, MSVC, Rust) and
made into unique C identifiers. A data index lists the strings, globals, cross references and vtables
of the image. C++ classes are recovered from the vtables, RTTI (Itanium and MSVC) and the code of
constructors and destructors: the hierarchy (inferred, and marked `likely`, without RTTI), every
virtual slot with its function and the class that owns it, constructor and destructor candidates,
object sizes, and names for the functions only vtables know (`Window::vf12`, `Label::~Label`).
Stripped programs name themselves too: the error and assertion calls that pass `__FILE__`,
`__LINE__` and `__FUNCTION__` give functions their source file and lines and, when only one
function carries it, their name (`Control::vf91` becomes `Control::get_combined_minimum_size`,
`likely`); registration tables (`{"print", luaB_print}`) give the names scripts call. In
the text a method takes `struct Control *this`, every class has one layout in `types.h` that
contains its bases' members, and virtual calls print through the class (`this->vt->vf35(this)`)
or generically (`VCALL(p, 35)(p)`); `xrefs --function Control::vf35` lists the virtual call sites
that can reach a method. Everything runs bottom-up over the call graph on all cores; the output is
the same for any number of threads. Mach-O arm64 images can be inspected with `info` only.

```sh
fast-decomp info ./app                                  # format, sections, imports, hints, debug pointers
fast-decomp functions ./app --name parse                # address, size, instructions, name, flags, source file
fast-decomp functions ./app --source scene/gui/control.cpp  # everything from one source file
fast-decomp functions ./app --reporters                 # the error functions found and their argument roles
fast-decomp disasm ./app --function main                # blocks, instructions, edges
fast-decomp ir ./app --address 0x401230 --stage ssa     # IR at a stage (lifted, ssa, opt, analyzed)
fast-decomp decompile ./app --function main             # one function, C, to stdout
fast-decomp export ./app --out ./app-decomp             # one file per function, index.tsv, types.h,
                                                        # strings.tsv, globals.tsv, xrefs.tsv, vtables.tsv,
                                                        # classes.tsv, methods.tsv
fast-decomp strings ./app --grep error                  # the strings and the functions using them
fast-decomp xrefs ./app --address 0x4c2a10              # who uses an address, what a function uses
fast-decomp vtables ./app                               # vtables, their classes and slots
fast-decomp classes ./app --tree --name Control         # the class hierarchy around a class
fast-decomp class ./app --name Window                   # one class: bases, vtables, slots, owners
fast-decomp bench ./app --profile                       # time per stage and phase, memory
fast-decomp selfcheck ./app --sample 2000               # every checker after every stage
```

`list_find` of the test corpus's `small/m.c` (gcc -O2), and what `decompile` prints for it (the
comment header is cut):

```c
struct node { int key; int flags; struct node *next; char name[16]; double w; };
struct node *list_find(struct node *p, const char *name) {
    while (p) { if (strcmp(p->name, name) == 0) return p; p = p->next; }
    return NULL;
}
```

```c
struct s_1500_0 { /* likely: the fields this function accesses */
    uint8_t _pad_0x0[8];
    uint64_t f0x8_64; /* struct s_1500_0 * */
} __attribute__((packed));

// 0x1500 list_find (66 bytes)
// likely: the result (heuristic)
struct s_1500_0 *list_find(struct s_1500_0 *a1, void *a2)
{
    if (a1 == NULL) {
        return NULL;
    }
    do {
        if ((uint32_t)strcmp((char *)a1 + 16, a2) == 0) {
            return a1;
        }
        a1 = (struct s_1500_0 *)a1->f0x8_64;
    } while (a1 != NULL);
    return NULL;
}
```

A C++ method (`tests/classes_fixture.cpp` of `fd-pipeline`, `c++ -O2`), what `export` writes for
it and its class in `types.h` (comment header cut; the virtual call's arguments are its
implementations' parameters, known once the whole program ran):

```c++
struct Derived : Base {   // Base { long a; int b; virtual ~Base(); virtual long get(long) const; ... }
    long c; double d;
    void put(long v) override { c = v + b; d = d * 2; a = this->get(v); }
};
```

```c
uint64_t Derived__put(struct Derived *this, uint64_t a2)
{
    double v1, v2;
    void *v3;
    uint64_t v4;

    v1 = this->f0x20_f64;
    v2 = v1 + v1;
    this->f0x18_64 = (uint64_t)(int32_t)this->f0x10_32 + a2;
    v3 = (void *)(uint64_t)this->vt;
    this->f0x20_f64 = v2;
    v4 = ((struct Derived_vtbl *)v3)->vf2_get(this, a2) /* likely */;
    this->f0x8_64 = v4;
    return v4;
}

/* class Derived: Base at +0; 40 bytes; 1 own fields */
#define FD_FIELDS_Derived FD_FIELDS_Base \
    union { uint64_t f0x20_64; double f0x20_f64; };
struct Derived { struct Derived_vtbl *vt; FD_FIELDS_Derived } __attribute__((packed));
_Static_assert(sizeof(struct Derived) == 40, "");
```

## Status

On a 6-core VM ([STATUS.md](docs/STATUS.md) has the tables): SQLite (1,646 functions) exports in
about 0.3 s; the Godot editor (133 MB, 137,813 functions) is decompiled in about 15 s with under 1 GB
of memory; OpenTTD (MSVC, 112,712 functions) in about 3 s. Every corpus binary passes `selfcheck`
(IR verifier after every stage, equivalence of the IR before and after each stage on random
states, the emitted program against the IR) with no failure and no internal error.

What is marked: every fact that is a heuristic prints `likely` (most results, recovered structures,
pointer kinds from names); unknown instructions print as `__unknown(...)` effects, unresolved
jumps and undecided values visibly. What is not handled: exception handlers (try/catch is shown as
funclets and calls, not as C), x87 floating point (bounded unknown effects), AVX-512, AArch64 (only
loaded), packed or self-modifying code. Output does not recompile as a whole yet (declarations of
callees and globals are missing in places).

**Premises.** The output relies on a few facts it does not prove per function, listed in
[DESIGN.md](docs/DESIGN.md#premises): callees follow the calling convention (callee-saved
registers, stack pointer, which registers carry arguments and results), the floating-point
environment and the direction flag are the convention's defaults, calls return to their caller
with its frame intact, code does not modify itself and read-only memory does not change, pointers
not derived from the stack pointer do not touch the function's private stack slots, unused loads
may be dropped, and the stack protector check passes. A function whose code visibly breaks one is
flagged.

License: [MIT](LICENSE).
