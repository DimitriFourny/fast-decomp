# C++ classes: the class model

What a modder of a C++ game thinks in: classes, their bases, their virtual methods and which
class overrides which. `crates/fd-classes` builds one `ClassIndex` per program from what the image
says (the vtables `fd-data` finds, RTTI) and from a scan of the machine code of the functions
around the vtables; `fd-pipeline` names functions with it, writes it into headers and the export,
and `fast-decomp classes | class | xrefs --class` query it ([CLI.md](CLI.md)).

The model is **index and naming**: it changes no IR, no `Summary`, nothing the C text means.
What the binary's own metadata (RTTI, symbols) states is `rtti`; everything inferred is `likely`,
with its evidence, in the API, `classes.tsv`, `methods.tsv`, headers and the CLI.

Code: `crates/fd-classes/src/` (`lib.rs` the model and its API, `rtti.rs` the RTTI readers,
`code.rs` the code scan, `build.rs` tables to classes, hierarchy, slots, constructors, sizes and
names, `infer.rs` the hierarchy without RTTI and its evaluation), `crates/fd-pipeline/src/classes.rs`
(names, headers, files, reports).

```rust
let index = ClassIndex::build(&Input { view: &view, vtables: &statics.vtables, program, image, options });
for role in index.roles(entry) { /* Slot { class, table, slot } | Structor(i) */ }
let (class, table) = index.table_at(address_point)?;        // vtable address -> class, subobject
for (c, f) in index.implementations(class, 0, 12) {}       // what `obj->vt[12]` can reach
```

`Session::class_index()` builds it on first use (after the data statics; a run builds it before
the function phase, beside the name table), on the session's pool.

## 1. The model and its API (the contract for the next stages)

Dense ids, flat arrays, no per-class heap graph. `ClassId(u32)`; classes ordered by their primary
vtable's address, then the classes RTTI names only as bases, by type record: the order of a run
does not depend on threads.

| Item | Fields |
| --- | --- |
| `Class` | `name` (demangled: `Godot::Node`, `Box<int>`; else `class_<hex of the primary vtable>`), `ident` (C identifier, unique among classes: `anon__Same`, `anon__Same_2`), `raw` (`N5Godot4NodeE`, `.?AVWindow@@`), `name_source` (`rtti`, `symbol` for a `_ZTV` symbol, `address`), `type_info` (the Itanium `type_info` / MSVC type descriptor that *is* the class; 0 without RTTI), `hierarchy` (`rtti`, `likely`, `unknown`), `size` (`likely`), `is_abstract` |
| `Base` | `class`, `offset` (of the base subobject; `None` for an MSVC virtual base, whose offset is a run-time one), `is_virtual`, `public`, `status`, `evidence` (inferred edges) |
| `ClassTable` | `class`, `address` (the address point a constructor stores), `offset` (the subobject it is for: Itanium minus offset-to-top, MSVC the locator's offset), `vtable` (fd-data's table), its slots |
| `Slot` | `function` (0: a pure-virtual import or a null slot), `owner`, `kind` (`introduced`, `override`, `inherited`, `pure`, `destructor`, `deleting-destructor`, `thunk`, `unknown`), `status`, `target`/`adjust` (thunks), `folded` |
| `Structor` | `function`, `class`, `kind` (`constructor`, `destructor`, `deleting-destructor`), `evidence` (`installs`, `slot`, `called-by-dtor`, `frees`, `returns-this`, `after-alloc`, `symbol`), `number` |
| `Role` | `Slot { class, table, slot }` or `Structor(index)`: a function has several (inherited slots, folded code, a destructor slot) |
| `DerivedName` | `Virtual { class, offset, slot }`, `Structor { class, kind, number }`, `Thunk { target, adjust }` |

Queries (all binary searches or ranges; `subtree`, `implementations`, `base_offset` walk the
graph):

| Query | Answer |
| --- | --- |
| `roles(entry)` | every role of the function: (class, table, slot) and constructor / destructor candidacies |
| `slot(class, table, slot)` | the slot's function, owner, kind, thunk adjustment |
| `bases(c)`, `derived(c)`, `subtree(c)` | direct bases with offsets and flags; direct derived classes; the class and every descendant |
| `tables(c)`, `primary(c)`, `table(c, offset)` | the class's vtables by subobject offset |
| `table_at(address)` | the class and table of a vtable address point (what a constructor stores, what an object's vptr holds) |
| `implementations(c, offset, slot)` | the distinct functions a call through that slot of an object of static type `c` can reach in `c`'s subtree (each derived class's table for the same subobject; thunks as their targets) |
| `base_offset(c, b)` | where base `b` sits in `c` |
| `structors(c)`, `references(table)` | constructor and destructor candidates; the functions whose code refers to the table |
| `derived_name(entry)` | the name the model gives the function |

**What the next package uses it for.** Typing `this`: every function's roles give the class of
its first argument (a slot of class `C`'s table at subobject `k` receives `C*` adjusted to `k`;
a thunk receives the subobject; a constructor or destructor candidate `C*`). Class layouts:
`bases` with offsets give the base-class prefixes, `size` the size when known. Virtual calls
(`load vptr; load slot k; call`): when the receiver's class is known, `table(c, offset)` and
`slots` name the slot (`c.vf12` or the owner's method name) and `implementations` lists what it
can reach; when only the loaded vptr is a constant, `table_at` gives class and subobject.

## 2. Tables to classes

1. **Tables used**: `fd-data`'s vtables with evidence `symbol`, `rtti`, `msvc` or `layout`
   (`stored` exists only after a run; MSVC images without RTTI therefore have no classes: see
   Limits).
2. **Construction vtables** (Itanium virtual inheritance) are left out: a `_ZTC` symbol covers
   them, or a VTT names them: a run of at least two words pointing at address points (or at the
   null slots just before one) whose first entry is a class's primary table and among which is
   one of that class's own secondary tables; the other groups it names are construction groups.
3. **Tables split by null slots are joined.** gcc leaves an abstract class's destructor slots
   null, and some entries point into code discovery made no function of: `fd-data`'s run of
   function pointers ends there, and what follows reads as another table (two zero words look
   like an RTTI-less header) or as nothing. A table extends over the following words that are
   null or point into code, through tables whose only evidence is an RTTI-less header that no
   code refers to and no symbol names, up to the next table's header; in an RTTI image or behind a
   `_ZTV` symbol. Godot: 818 such fragments (CanvasItem's 87 slots were found as 36 + 20 + 16 + 8);
   OpenTTD: `Blitter_32bppBase`'s 21 slots were 8 + 1 + 12.
4. **Grouping.** Itanium: a table with offset-to-top 0 starts a group, the tables right after it
   with a negative offset-to-top and the same `type_info` (or none) are its secondaries; the
   groups of one `type_info` are one class (the group whose primary some code refers to, else
   the one a `_ZTV` symbol names, else the first; the others are duplicates, left out). MSVC: one
   class per type descriptor, one table per locator offset. The class's identity is the
   `type_info` / type descriptor, never its name: the two `(anonymous namespace)::Same` of two
   translation units are two classes.
5. **Classes only RTTI knows**: every type record reached through base lists becomes a class
   without tables (abstract bases whose vtable the linker dropped: Godot 256, among them
   `StreamPeer`, `MethodBind`, `CommandQueueMT::CommandBase`).

## 3. RTTI (status `rtti`)

**Itanium** (`rtti.rs`): `__class_type_info {vptr, name}`, `__si_class_type_info {.., base}`,
`__vmi_class_type_info {.., u32 flags, u32 count, count × {base, i64 offset_flags}}`
(`offset_flags`: bit 0 virtual, bit 1 public, offset from bit 8; a virtual base's "offset" is the
position of its offset in the vtable, read from the class's primary table). Which kind an object
is: its vptr points into one of the three `__cxxabiv1` vtables, named by an import or a symbol;
in a stripped image with the runtime linked in (mingw: Godot) the objects are grouped by vptr
value and a group's kind is the layout more than half of its members read as. gcc writes the
name of a type with internal linkage as `*N12_GLOBAL__N_14SameE`: the `*` is skipped.

**MSVC** (x64, image-relative): the locator `{1, offset, cd, td, chd, self}` (self must match);
the hierarchy `{0, attributes, n, bca}`; the base class array lists the class itself, then its
bases depth first, each descriptor `{td, contained, mdisp, pdisp, vdisp, attributes, chd}`; the
direct bases are entry 1 and each next entry past the previous one's `contained` subtree. A base
with `pdisp ≥ 0` is virtual (offset `None`). Each base's own hierarchy is read through its
descriptor's `chd`.

**Robustness.** Every pointer, count and RVA is checked; a record that does not read is
`Unknown` (its class's hierarchy is `unknown`), never guessed. Base lists of more than 4,096
entries are refused; each type record is read once (cycles terminate); the class graph's cycles
(a malformed base list) are broken by dropping the edge that closes one (`cycles_broken`). Tests:
hand-built records with a self-referencing `si`, a `vmi` claiming 2^31 bases, pointers outside the
image, hierarchy counts of 4,000,000, base arrays pointing outside, inconsistent `contained`
counts; 20,000 mutants each of the compiled fixture's data (`.data.rel.ro`, `.rodata`,
`.rela.dyn`) and of the hand-built MSVC image's `.rdata` (release; 3,000 each with overflow
checks): no panic, at most 10 s per mutant (measured: 1.4 ms and 0.6 ms on average).

## 4. The code around the tables (`code.rs`)

The model must exist before the function phase (names, headers and the next stages use it), so
it reads machine code, not the IR:

1. **Prescan**: every function's bytes are searched for `lea r64, [rip+d]` resolving to an
   address point, and, in an image whose absolute addresses are not relocated (node), any 32-bit
   immediate equal to one. Godot: 92 MB in 48 ms.
2. **Walk** of the functions that refer to a table, the slot functions of at most 48
   instructions (deleting destructors, thunks), and the callers of at most 1,024 instructions
   of the former (allocation sites): decoded once, block by block over the function's graph,
   with one abstract value per general register: unknown, `this + k` (the first argument
   register at entry), an address point, a constant, `new + k` (the result of the function's
   call number n). Block entry states are the meet of the predecessors' (equal or unknown),
   iterated to the fixpoint (a single pass without loops). Recorded in reverse postorder: stores
   of an address point (8 bytes, to `this + k` or `new + k`, with the block), calls and tail
   calls (target, first two argument values), returns (whether `rax` is `this`). Calls clobber the
   ABI's volatile registers; an instruction not modelled makes what it writes unknown (iced's
   instruction information for the few that write registers implicitly). Values through memory,
   the stack or vector registers are not followed: an event can be missed, never invented.
   Functions over 2,048 blocks or 40,000 instructions are skipped (Godot: 20 of 45,281).

**Allocation and deallocation functions**: by name (imports and symbols: `_Znwm`, `malloc`,
`??2@YAPEAX_K@Z`, `_ZdlPvm`, `free`, `??3@YAXPEAX_K@Z`, …), else inferred (`likely`): a callee that
at least 8 slot functions call last with `this`, that is in no vtable and stores no vtable into its
argument, is a deallocation function, *sized* when every such call passes a constant of at least
8 in the second argument and the constants take at least 3 values (Godot's `Memory::free_static(p,
false)` passes a flag); a callee whose result, for a constant first argument, gets a vtable stored
or is passed to an installer at 8 or more sites with at least 3 sizes is an allocation function.

## 5. The hierarchy without RTTI (status `likely`) and its measured accuracy

Used for every class RTTI says nothing about (all of them in an `-fno-rtti` image; in node, V8's
and node's own classes, built `-fno-rtti`; in Godot, `glslang` and a few others). Evidence
(`infer.rs`):

1. **Store order** (`store-order`): a function storing several vtables into one object slot
   (`this + k`, or `new + k` after an allocation), *within one basic block*, runs inlined
   constructors (base first) or destructors (own first). A destructor is a slot function that
   stores a vtable into `this`, a function that frees `this`, or what such a slot function calls
   on `this`; anything else is taken for a constructor. Consecutive distinct tables give "the
   earlier (constructor) / later (destructor) table's class is a base of the other's", at the
   difference of their subobject offsets. (Stores on different paths are an object built in one
   of several ways in one buffer — V8's stack frame iterator — and are no sequence.)
2. **Structor call** (`structor-call`): a function storing class X's table at `this + j` and
   calling, on `this + j`, a function that installs class B's primary table into its own `this`
   calls B's constructor or destructor: B is X's base at X's table offset. A constructor never
   calls a derived class's; a member object at `this + j` gets no vtable of X there.
3. **Resolution**: an edge proposed in both directions is dropped; of several bases proposed at
   one offset, an ancestor of another candidate is dropped, and of the rest the one with the most
   votes is kept when it has at least twice the next one's; otherwise none.
4. **Descent** (`shape` added to the evidence): code shows an ancestor when the constructor
   inlines its direct base's constructor, whose vtable store the compiler dropped, and calls the
   grandparent's. An edge D → A moves down to a class B whose primary table is at least as long as
   A's and shorter than D's, that holds one of A's *distinctive* functions (one slot number
   everywhere, at least 16 bytes of code, not `noreturn`: folded trivial bodies are no evidence),
   and shares with D a distinctive function A does not have there; the one sharing the most, if
   unique; repeated.
5. **Secondary tables** (`subobject`): the class whose primary table has the same length and
   shares the most distinctive functions, when unique.

A purely shape-based parent (the longest shorter table sharing the most) was measured and
dropped: 48 % precision on Godot (siblings that share inherited functions; folded code), most of
its mistakes wrong rather than merely too high.

**Measured** (`cargo run --release -p fd-classes --example classes_bench -- FILE --eval`): the
model built without RTTI against the RTTI hierarchy of the same image, over the classes RTTI
describes (class identities are kept, so the edges compare). Without RTTI a class without a
vtable of its own does not exist, so the reference is the *visible* hierarchy: each RTTI edge to
a base with a table, and for an edge to a base without one, the edges to its nearest ancestors
with tables.

| Binary | RTTI edges (from classes with tables) | visible | inferred | correct (precision) | of them direct RTTI edges | another true ancestor | wrong | recall (visible) | base is a true ancestor |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `small/cpp-gcc-O2` | 2 | 0 | 0 | – | – | – | – | – | – |
| fixture (`tests/fixture.cpp`, `-O2`) | 7 | 2 | 1 | 1 | 1 | 0 | 0 | 50 % | 100 % |
| `big/node` (RTTI part: libstdc++, ICU, node's RTTI classes) | 429 | 336 | 146 | 140 (95.9 %) | 140 | 5 | 1 | 41.7 % | 99.3 % |
| `big/godot-win64.exe` | 8,378 | 2,337 | 822 | 621 (75.5 %) | 618 | 195 | 6 | 26.6 % | 99.3 % |
| `big/openttd-msvc.exe` | 1,099 | 901 | 400 | 329 (82.2 %) | 329 | 70 | 1 | 36.5 % | 99.8 % |

By evidence (correct / inferred): node store order 19 / 21, structor call 120 / 125; Godot 117 /
120 and 513 / 711, descent 7 / 9 moved edges right; OpenTTD 58 / 74 and 284 / 340. **Reading:**
an inferred base is a true ancestor of the class in more than 99 % of the edges; it is the direct
base in 75 to 96 % (the rest name a grandparent: the direct base's constructor was inlined and
its vtable store removed); about a third of the visible edges are found (a class whose
constructors are all inlined into allocation sites, with nothing stored before or after, shows no
edge). No edge is claimed without code evidence.

## 6. Methods

**Owner** of the function `f` in slot `s` of class C's table at subobject `k`: walk the chain of
bases the table inherits from (for `k = 0` the primary bases; else the base subobject at offset
`k` and its primary bases) and take the most-base class whose table has `f` at `s`. A base
without a table of its own (RTTI knows it, its vtable is gone) has *phantom* slots: a function two
of its direct children hold at the same slot is taken for its; a slot such a base does not show is
looked for further up. **Kind**: `inherited` (owner is a base), `override` (owner is C, a base has
the slot), `introduced` (owner is C, no base has it; `likely` when the base has no table),
`thunk` (a secondary table's `add/sub/lea this, k; jmp f` (rcx or rdi), Itanium's virtual thunk
`mov r10, [rdi]; add rdi, [r10+d]; jmp`, or a `_ZThn<k>_` symbol: `target`, `adjust`), `unknown`
(an Itanium secondary table's entry whose subobject has no table: a thunk the compiler merged
with a copy of its target looks like any function), `pure` (a pure-virtual import, a function
named `__cxa_pure_virtual` / `_purecall`, a null slot, or a `noreturn` function in slots of three
or more tables at different slot numbers: `likely`). MSVC enters overrides of a secondary base
with `this` at the subobject, without a thunk: a non-thunk entry that differs from the
subobject's is an override.

**Folded** (identical-code folding): a function whose owners differ between its occurrences
(`return 0;`, `ret`, template instances of identical code) gets `folded`; each occurrence keeps
the owner its own chain gives, the function gets no derived name, and headers list the classes.
Godot: 41,082 slots (of 193,675).

**Destructors.** Evidence per class, then per *introducer* (the most-base class of the primary
chain whose table has the slot: a slot's meaning is fixed along the chain): symbols (`D0`/`D1`/
`D2`, `??_G`/`??_E`/`??1`: status `rtti`); else code (`likely`): Itanium, the pair (s, s+1) where
s+1 calls s on `this`, or frees `this` and one of them stores a vtable into `this`, or both store
one; MSVC, a slot function that frees `this` and stores the class's vtable into `this` or calls a
function that does. The best-scored pair (slot) per introducer wins: a class has one virtual
destructor. Proven: nothing (a `free(this)` after storing the vtable is strong evidence, not proof).

## 7. Constructors, destructors, sizes

A walked function that stores one of the class's tables into `this + 0` is a candidate
(`likely`): in a destructor slot → that destructor; in another slot → nothing claimed (a
virtual method that re-installs a vtable); called on `this` by a destructor slot's function, or
freeing `this` → a destructor (of the class it stores first); else a constructor candidate (of the
class it stores last), with `returns-this` (MSVC constructors return `this`) and `after-alloc`
(some caller passes it the result of an allocation) as further evidence. Numbered by address
within (class, kind).

**Sizes** (`likely`): the constant a deleting destructor passes, with `this`, to a sized
deallocation function; else the size of an allocation whose result a constructor candidate
receives or gets the class's primary table stored at offset 0; the most frequent when they
disagree. Godot `Control` 2,360 bytes, `HSeparator` 2,384; OpenTTD `Window` 192.

## 8. Names

A function without a name of its own (symbol, export, import, PDB, DWARF) gets the model's
(`NameSource::Vtable`, trusted below every other source, above `sub_<hex>`):

| Role | Shown as | C identifier |
| --- | --- | --- |
| a virtual method with one owner and slot | `Window::vf12` (`Multi::vf1_off8` for a function only a secondary table holds) | `Window__vf12` |
| destructor / deleting destructor (slot or candidate) | `Label::~Label`, `Label::~Label (deleting)` | `Label__dtor`, `Label__deleting_dtor` |
| constructor candidate | `Label::Label` (`(2)`, …) | `Label__ctor`, `Label__ctor_2`, … (by address) |
| thunk | `<target>_thunk` | the same |
| folded, or a pure slot | none (`sub_<hex>`): the header lists the classes | |

Class identifiers come from the RTTI or `_ZTV` name (`fd_names::Demangler::rtti_class`, NAMES.md),
else `class_<hex of the primary vtable>`; equal ones get `_2`, `_3` in id order. A function
identifier already taken gets `_2`, `_3` in address order. **Stability**: a derived name depends
on its owner class's name and the slot number only; the slot number stays while the class and its
bases keep their virtual functions (a new virtual function in a base renumbers the slots after
it); unrelated classes never change it; `class_<hex>` changes with the vtable's address.

Functions named by the model (they had no name; before, they printed as `sub_<hex>`): Godot
62,062 of 137,813 (all but two had `sub_<hex>` names before: 75,749 now), OpenTTD 7,208 of
112,712, node 0 (unstripped: every function the model names has a symbol, which it keeps).

## 9. In the pipeline

Headers ([PIPELINE.md](PIPELINE.md)): ` * class: Control (slot 35, overrides Node::get_argument_options…;
also inherited by 1,422 classes)`, ` * class: thunk in slot 1 of the table of Multi for its subobject at
+0x10: adds -0x10 to this, then Multi::a2()`, ` * constructor candidate of Label [likely: installs,
after-alloc]`, ` * destructor of Label (deleting) [likely: installs, slot, frees]`, ` * class: one
body in the slots of unrelated classes (identical code; owner ambiguous): …`; at most 4 roles. The
export writes `classes.tsv` and `methods.tsv`, and `vtables.tsv` gains `class_id` ([CLI.md](CLI.md)).
`fast-decomp classes`, `class`, `xrefs --class` and `--function Window::vf12` read the model
without decompiling anything.

## 10. Measured

`classes_bench FILE --threads 6 --repeat 5` (release, through `tools/heavy`; the image loaded and
discovered first, not counted):

| Binary | Classes (RTTI / only bases) | Tables | Edges rtti / likely | Slots: intro / override / inherited / pure / dtor / deleting / thunk / unknown | Folded | Ctor / dtor candidates | Sizes | Build | Model RSS |
| --- | --- | ---: | --- | --- | ---: | --- | ---: | ---: | ---: |
| `small/cpp-gcc-O2` | 3 (3 / 1) | 2 | 2 / 0 | 4 / 0 / 0 / 0 / 2 / 2 / 0 / 0 | 0 | 0 / 0 | 2 | 0.4 ms | – |
| `big/node` | 4,300 (403 / 6) | 4,459 | 431 / 2,005 | 16,577 / 4,608 / 6,982 / 2,278 / 3,493 / 3,486 / 562 / 160 | 14,305 | 2,230 / 2,254 | 1,508 | 0.36 s | +9 MB |
| `big/godot-win64.exe` | 8,743 (8,606 / 256) | 8,582 | 8,523 / 0 | 21,839 / 40,422 / 112,597 / 7,303 / 5,656 / 5,659 / 60 / 300 | 41,082 | 1,149 / 9,025 | 7,744 | 0.46–0.49 s | +5 MB |
| `big/openttd-msvc.exe` | 1,163 (1,163 / 31) | 1,158 | 1,101 / 0 | 1,635 / 2,800 / 8,004 / 0 / 0 / 736 / 29 / 0 | 255 | 2,142 / 380 | 1,103 | 46 ms | +1 MB |

Godot's build, by phase (thread 0's wall time): tables 9 ms, prescan 48, RTTI 28, walk 175
(45,281 functions, 5.2 M instructions; thread time 0.68 s), hierarchy 62 (inference over the 137
classes without RTTI), slots 91, constructors and sizes 34, names 34.

**Against the sources** (Godot 4.3-stable and OpenTTD 14.1 headers, read by hand and with a small
counting script over the class bodies, `#ifdef TOOLS_ENABLED`/`DEBUG_ENABLED` taken as on):

- Godot, slot counts equal for all 27 classes checked: `Object` 38 (19 virtual functions, 17
  `MTVIRTUAL` ones, the destructor pair at 36/37), `RefCounted` 38, `Resource` 53, `Node` 51 (+13
  new), `CanvasItem` 87 (+36), `Control` 102 (+15), `Separator` 102, `HSeparator` 102,
  `Container` 104, `BoxContainer` 104, `HBoxContainer` 104, `BaseButton` 104, `Button` 105,
  `Label` 102, `Node2D` 87, `Node3D` 55, `Sprite2D` 87, `Timer` 51, `Viewport` 63, `Window` 70,
  `Range` 103, `Slider` 103, `ScrollBar` 103, `TextureRect` 102, `Panel` 102, `LineEdit` 102,
  `Popup` 71; bases all equal (RTTI). Own slots (owner = the class) equal to the source's
  overrides + new virtuals + the 12 `GDCLASS` overrides + the destructor pair for `HSeparator`
  14, `Separator` 15, `Container` 20, `BoxContainer` 17, `BaseButton` 20, `Button` 17, `Label`
  16, `Range` 16, `Slider` 16, `TextureRect` 15, `LineEdit` 24; 2 to 7 fewer for `Node`,
  `CanvasItem`, `Node2D`, `Node3D`, `Sprite2D`, `Timer`, `Viewport`, `Window`: overrides whose
  code is identical to the base's (the `GDCLASS` `_validate_propertyv`-style forwarders collapse
  to the parent's code and are folded into it), pure and null slots of `CanvasItem`.
- OpenTTD, slot counts equal for all 24 classes checked: `Window` 48, `Vehicle` 23,
  `BaseStation` 8, `Station` 8, `Waypoint` 8, `Train`/`RoadVehicle`/`Ship`/`Aircraft`/
  `EffectVehicle`/`DisasterVehicle` 23, `ChunkHandler` 5, `PoolBase` 2, `ScopeResolver` 5,
  `ResolverObject` 5, `NetworkSocketHandler` 1, `NetworkTCPSocketHandler` 4, `Blitter` 21,
  `VideoDriver` 31, `Driver` 4, `MusicDriver` 8, `SoundDriver` 6, `FontCache` 13,
  `TextfileWindow` 51. Own slots equal to overrides + the scalar deleting destructor for `Train`
  20, `RoadVehicle` 20, `Ship` 19, `Aircraft` 18, `EffectVehicle` 3, `DisasterVehicle` 3,
  `Station` 8, `Waypoint` 8, `TextfileWindow` 10 (its 5 `MissingGlyphSearcher` overrides are in
  its table at +0xc0).
- Multiple inheritance: `ClientNetworkContentSocketHandler` (`NetworkContentSocketHandler` at 0,
  `ContentCallback` at +0x50, `HTTPCallback` at +0x58; tables of 11, 6 and 4 slots, as the
  source's 10 + 5 + 3 virtual functions and destructors), `NetworkContentListWindow` (`Window`
  at 0, `ContentCallback` at +0xc0; 48 + 6), `Blitter_32bppSSE2` (`Blitter_32bppSimple` at 0,
  `Blitter_32bppSSE_Base` at +8; 21 + 1); the fixture's `Multi` (`I1` at 0, `I2` at +0x10, the
  override of `I2::a2` a thunk adding -0x10) and `Diamond` (`VL`, `VR` with the virtual base `VB`).

**Method ownership against node's symbols** (each primary-table slot whose function has a C++
symbol: is the class of the symbol the slot's owner?), 30,560 slots: 20,791 agree (68 %); 5,865
name a class unrelated to the slot's class in the model, and the function is folded (template
instances of identical code, `ReqWrap<…>::Cancel`, or a base edge the inference missed); 3,367 name
a class the model does not have (abstract bases without a vtable in an image without RTTI:
`v8::ArrayBuffer::Allocator`, and lambda classes whose demangled forms differ); 499 name an
unrelated class without folding (a missing base edge: node and V8 are built `-fno-rtti`); 26 name
an ancestor the owner should have been (a slot match missed through a base without a table); 12
name a class below the owner (an inverted or too-high edge). Inherited slots showing the base's
name count as agreement (that is the owner).

**Pipeline cost** (`fast-decomp bench` on Godot, 6 jobs, two alternating pairs against `main`,
through `tools/heavy -m 6G`): the model 0.53–0.57 s before the function phase (beside the name
table's demangling; the names' share grows from 2–6 ms to 76–92 ms for the 62,062 derived
names), total +0.25 to +0.8 s of 17.5–17.7 s; peak RSS 1,007–1,053 → 1,020–1,106 MB; C text +11.6
MB (845.0 → 856.6 MB, the header lines). Export: `classes.tsv` 2.2 MB, `methods.tsv` 21.6 MB.

## 11. Limits

- MSVC images built without RTTI (`/GR-`) have no class: their vftables have no header evidence
  before a run, and adjacent vftables are one run of function pointers.
- In an image with neither RTTI nor symbols, a table split by null slots stays split (a fragment
  cannot be told from a class nothing constructs).
- Without RTTI, about a third of the visible base edges are found, and a quarter of the found
  ones name a grandparent (section 5). Classes whose vtable the linker dropped do not exist.
- Owners through a base without a table rest on its children (phantom slots); with one child the
  child owns what it inherited (`introduced`, `likely`).
- Destructor slots, pure virtuals found by shape, constructor and destructor candidates, sizes,
  allocators found by shape: all `likely`. A virtual `release() { delete this; }` frees `this` but
  installs nothing: not taken for a destructor.
- The code walk follows registers only: a `this` spilled to the stack, vtable pointers stored
  through vector registers (`movq xmm0, rax; punpcklqdq; movups [rdi], xmm0`) are missed.
- MSVC virtual base offsets are run-time ones (`None`); Itanium's are read from the class's own
  primary table (the complete object's layout).
- Derived names use the model built before the run; slot numbers change when a base gains a
  virtual function.

# Part 2: classes in the text

The class model of part 1 is used by the type stage, the emitter and the cross references: a
method takes `struct Control *this`, every method, constructor and destructor of a class adds to
one layout per class in `types.h`, a virtual call prints `this->vt->vf35(this, a, b)`, and
`fast-decomp xrefs --function Control::vf35` lists the sites that can reach it. Everything here
is presentation (DESIGN.md): no IR, no `Summary` and no sound set changes, every fact derived
from the class model is `likely`, and the text stays byte-exact (the AST check and the compiled
tests below).

Code: `crates/fd-analysis/src/types/` (`shapes.rs` class views, `vcalls.rs` recognition,
`unify.rs` the class rule of the merge), `crates/fd-analysis/src/interface/present.rs` (virtual
call arguments), `crates/fd-pipeline/src/` (`classtypes.rs` C names, `this`, vtable types;
`classdecl.rs` layouts; `facts.rs`, `typedecl.rs`; `vcalls.rs` the site index, arguments,
header lines; `data.rs` cross references; `run.rs`), `crates/fd-emit/src/print/expr.rs`
(printing), `crates/fd-data/src/vcalls.rs` (`VcallIndex`).

## 12. `this`

`ClassTypes::this_class(entry)` (before the function phase, from the roles): a slot of class
`C`'s table for subobject `k` gives, for `k = 0`, the slot's **owner** (the class whose
implementation it is: `Node::vf35` inherited by 300 classes is a `Node` method); for `k ≠ 0`
the base subobject's class at `k` (`subobject_class`: the most derived base at that offset; a
this-adjusting thunk's target is in the primary table and gets the full object); a constructor
or destructor candidate its class; pure slots nothing. `this` arrives in the first integer
argument register, except that on an Itanium image (System V, mingw: no MSVC RTTI) a method
that returns its first argument's entry value returns a class or structure by value through a
hidden slot that comes first: its `this` is the second argument (`TypeContext::
return_slot_first`; before this rule Godot printed about 3,000 `this->vt = (void *)0x3f800000;`
stores of results, and `Object` collected 394 fields). With several roles, the class every other
role's class derives from at offset 0; when the roles disagree beyond that (folded code shared
by unrelated classes), nothing. The type stage gets it as `TypeContext::this_class`: the entry
value of the first integer argument (`rdi`, `rcx`) gets `PTR_LIKELY` and its view the class tag
`Tag::class(id)` (bit 63 set: no function or library tag has it), even without field accesses.
It composes with the lattice: a `this` the code proves to be a float is a conflict and stays an
integer. The parameter is named `this` (reserved in `cnames.rs`), and the text names the class:
`uint64_t Control__vf35(struct Control *this, uint64_t a2)`.

Two more sources give an object its class (`shapes.rs`): an object whose vtable pointer
(offset 0) the function stores a constant address point into (an inlined constructor:
`ClassFacts::vtable_class`; of several, the most derived one, none when unrelated), and a value
passed as `this` to a method or structor of a class (its summary's tag), when the value has no
field of its own or all its fields lie inside that class's known size. The last one is a lower
bound: a derived class's destructor passes `this` to its base's, and before the size rule
OpenTTD's `Window` (192 bytes) collected 307 fields of derived windows; a value with fields
beyond the class keeps its own structure, and the merge decides (it may join the class's
component; a structure of a component with a class is named after the class:
`#define s_1408_0 Control`).

## 13. One layout per class

**Collecting.** Every function's views with a class tag have that tag, so the whole-program
merge (TYPES.md section 3) unions them like any tag's views; merges with other tags pass its
compatibility test, and **two classes are never one structure** (`refused_classes`: a derived
method passing `this` to a base method would otherwise glue `Control` and `CanvasItem`).

**Ownership** (`classdecl.rs`). A field of class `C` at offset `o` belongs to `C`'s primary base
`B` (its non-virtual base at offset 0) when `o` lies inside `B`'s macro: `B`'s known size, else
the end of `B`'s fields (grown by what moved into it). Fields move up to a fixpoint, one level per
round; a move only grows a base, so the result does not depend on the order of the classes,
and every class derived from `B` sees the same fields of `B`. A field inside a base subobject
at a non-zero offset (multiple inheritance) is copied into that base, relative to it, and kept in
`C`. Risks: with sizes unknown, a field of a derived class that no method of the base touches,
below the end of the base's evidence, is the base's; with Itanium's reuse of a base's tail
padding (a derived class's first member inside the padding of its non-POD base), a derived member
below the base's size is the base's. Measured below (section 18).

**Sizes.** The model's sizes (`likely`) bound a class's macro: a field that starts beyond it is
counted (`beyond_size`, it measures how wrong a size or an ownership is) and declared in the
class's own structure only (the `_beyond_size` lane), so derived classes still start their own
members at the size. No field a function's text prints is ever dropped.

**Declarations** (`types.h`, classes first, bases before derived classes). Choice: macro chains.
The plan-9 / Microsoft extension (`struct Control { struct CanvasItem; ... }`) needs
`-fms-extensions` (the dialect has none) and still types `vt` with the root class's vtable type;
explicit nesting makes every access `ctl->base.base.f0x18_64` and needs a cast at every upcast;
flattening repeats every inherited field in every class (Godot: 8,743 classes, chains of 10).
A macro of a class's *own* members that starts with its base's keeps names short and the same
along the chain, compiles in plain gnu17, and keeps `types.h` small:

```c
#define FD_SLOTS_Rect \
    fn_t vf0_dtor; \
    fn_t vf1_deleting_dtor; \
    fn_t vf2_area; \
    fn_t vf3_name;
struct Rect_vtbl { FD_SLOTS_Rect } __attribute__((packed));
_Static_assert(sizeof(struct Rect_vtbl) == 32, "");

/* class Rect: Shape at +0; 24 bytes; 2 own fields */
#define FD_FIELDS_Rect FD_FIELDS_Shape \
    union { uint64_t f0x8_64; double f0x8_f64; }; \
    union { uint64_t f0x10_64; double f0x10_f64; };
struct Rect { struct Rect_vtbl *vt; FD_FIELDS_Rect } __attribute__((packed));
_Static_assert(sizeof(struct Rect) == 24, "");
```

Every structure is packed, gaps are padding members, overlapping fields are union lanes, sizes
are asserted (TYPES.md section 4). The vtable pointer is the first member, typed with the
class's own vtable type (`ctl->vt->vf35`); the vtable type is again a macro chain whose slot `k`
is at byte `8 * k`. A base at a non-zero offset is an overlaid member: `union { struct { vt;
FD_FIELDS_Multi }; struct { uint8_t _at_Other_base[40]; struct Other Other_base; }; }`, so
`&w->Other_base` is `(char *)w + 40` and `w->Other_base.vt` its vtable pointer. A class the
model knows only from RTTI base lists (MSVC lists non-polymorphic bases too) that is no class's
base at offset 0 has no `vt`. Upcasts at offset 0 are plain casts (the same address); the text
casts a method's object to its class when it passes another type
(`Base__Base((struct Base *)v1)`, `CallFact::this_cast`). Field names stay offset-based.

A function's own text declares no class layout: a one-line reminder,
`struct Control; /* likely: a class, its layout is in types.h; fields used here: f0x18_64, … */`.
Fields that overlap a vtable pointer are no fields (the text reads and writes it through `vt`).

## 14. Virtual calls

**Recognition** (`vcalls.rs`, on the SSA form after the analysis): a call or tail call whose
target is `load(load(object + d) + 8·k)` (64-bit loads, `k` below 16,384) with the object, or
`object + c`, in the first argument register. The vtable pointer's value gets no structure view
(it is a table, not an object). Without the type stage (`--no-types`) the calls are recognised
too, without classes. The receiver's class is its view's class tag.

**Printing** (the emitter checks the shape on its own expressions, so the text is exact whatever
the facts say):

| Case | Text |
| --- | --- |
| the object is a class pointer, the vtable pointer loaded in the call | `this->vt->vf35(this, a2)`; a secondary table `w->Other_base.vt->vf2(..)` |
| the vtable pointer in a variable (read before a store), class known | `((struct Derived_vtbl *)v2)->vf2_get(this, a2)` |
| the class is not known | `VCALL(p, 35)(p, ..)`, `VTCALL(v, 35)(..)` (prelude macros: the same two loads) |
| a slot read into a variable (gcc's speculative devirtualization compares it) | `v5 = (uint64_t)this->vt->vf34;` then `((fn_t)v5)(this)` |
| a vtable pointer stored (constructors, destructors) | `this->vt = (void *)&vtable_Label;` |
| a proven receiver | `Label__vf35(this, a2) /* virtual call, resolved: the receiver's vtable is stored above */` |

Slot members are named `vf<k>`, with the method's name when the introducing class's function
has one (`vf2_area`, `vf12_MemoryInfo`, `vf0_dtor`, `vf1_deleting_dtor`).

**Arguments.** An indirect call's list is the prepared-register guess (INTERFACE.md section 3),
which drops an argument the caller passes on untouched; the receiver is always added. For a call
whose class is known, the implementations in the receiver's subtree (`Descendants::
implementations`: the slot of every class whose primary chain contains it) have summaries, but
the schedule is bottom-up over *direct* calls: whether an implementation's summary exists when
its virtual caller runs depends on the threads. So the decision waits for the end of the
bottom-up pass: a site whose printed argument registers differ from the union of its
implementations' parameters gets its function reprocessed in the second pass (with return and
kind demand), printing those registers (`InterfaceContext::virtual_args`, presentation only).
Measured (section 18): few sites have a class, so it is cheap.

**Exact receivers.** The vtable pointer was stored by this function, in the same block, with a
constant address point, and between the store and the load only pure operations, loads, stores
to other bytes of the same object and stores to the frame (premise P6) happen: no call (a
constructor *call* proves nothing), no unknown effect, no store through another pointer. The call
then reaches exactly the function in that slot of that table (read-only memory, premise P5): it
prints by name and the cross references record a direct call. Compilers usually devirtualize
these themselves (gcc `-O2` even with `-fno-devirtualize`), so they are rare in optimized code.

## 14a. The class flow

A value's class from its own function (`this`, a stored vtable, a value passed as `this`) is
what sections 12 and 13 give. The class flow (`fd-analysis/src/types/flow.rs`, the evidence;
`fd-pipeline/src/classflow.rs`, the solve) gives classes to what the program moves objects
through: parameters, results, fields, globals, frame slots and what a pointer parameter points
to. Presentation only and `likely`, like every class.

**Evidence records** (first pass, type stage: `Types::flow_locals`, `Types::flow`). The
*locals* of a function are its lattice classes (TYPES.md section 1) that may hold an object
(64 bits, not a frame address, not decided an integer or a float), named by their smallest
instruction id (the same value in the second pass). Per local, where its class comes from:
a parameter slot, a direct call's result (`Result`), a virtual call's result (`VResult`: the
object and the slot), a 64-bit load at a constant offset of another local (`Load`), from a
frame slot (`FrameLoad`) or a global (`GlobalLoad`), and objects known to be of a class
(`Built`: a vtable stored into it, the most derived per object value; passed as `this` to a
constructor candidate; the result of a `dynamic_cast`, below); and where it goes: an
argument of a direct call (`Arg`) or of a virtual call (`VArg`), a store into a field, a frame
slot or a global, the result (`Return`, or `Forward` for a tail call). An address passed as an
argument names a *cell*: `&local` (`ArgFrame`), `&obj->member` (`ArgField`), `&global`
(`ArgGlobal`). Something else reaching a parameter, a cell or the result (a constant, a number,
a value with no source) is recorded too (`…Other`): it makes them unknown. Each record also
says which locals the text shows (a view, a parameter, the result, a virtual call's object),
how far their accesses and slots reach, and `TypeShape::points` (the parameter slots whose
pointee the function reads or writes, itself or through its callees) lets callers leave out
address arguments nobody reads through. The pipeline keeps a compact copy per function
(`FlowRecord`: 20 bytes per local, 16 per fact; arguments and results that are no object are
one bit per callee slot, not facts) until the solve.

**Cells and the join.** The solve's unknowns are per function its parameter slots and its
result, and the cells: `Field(owner, offset)` (the class whose layout holds the offset: the
most-base class of the object's primary chain whose known size the field starts in, as
`classdecl.rs` attributes fields; none beyond the object's own known size), `Global(address)`,
and per function and slot `DerefIn` (what the callers' cells hold where the parameter points:
read by the function) and `DerefOut` (what it stores there: given back to every caller's
cell). A frame slot is private to its function's record. A load through a parameter's entry
value reads `DerefIn ⊔ DerefOut` there, a store writes `DerefOut`; a call passing a cell's
address links the callee's offsets (`derefs`: those it reads or writes through the parameter,
transitively through the callees it passes the pointer to, at most 32 per slot) with the cell
at the same offsets. So `Ref<T> f()` returning through a hidden slot types the caller's frame
slot, `fill(&p)` types `p`, and a setter's `this->m = v` types the field from the setter's
callers. Two classes meet as their nearest common ancestor through primary bases; unrelated
classes give the lattice's top, no class.

**Unknown evidence leaves no class.** The solve runs to a fixpoint in rounds (a round
evaluates the records whose inputs changed in the round before; a record's locals are a small
local fixpoint over its loads and frame slots), then a second phase gives every value still
without a class the top where it flows: a parameter one caller passes an object of unknown
class, a field one function stores an unknown value into, a result one return gives an unknown
value, have no class. A conflict flows on as well (a local reading a top cell is a top). Only
null constants are no evidence. Measured on the fixture, the lenient join (ignoring unknown
values) typed `cast_width(Shape *s)` as `Square *` because its other caller passes an untyped
field: a wrong class, which the rule removes; on Godot it costs 13 % of the typed receivers.

**Parameters** take the flow only when their callers are all known (demand's rule: not
exported, not an entry point, not address-taken, a direct caller) or the function is a virtual
method: its parameters then come from its direct callers and from the virtual calls through its
slot whose receiver's class is known (`implementations`: the slot is the contract of every
override). A virtual call's result is the join of its implementations' results.
**`dynamic_cast`**: a call passing two RTTI records of classes (`__dynamic_cast(p, &typeid(A),
&typeid(B), hint)`, Itanium; `__RTDynamicCast(p, delta, &A, &B, ref)`, MSVC) returns a `B` or
null: the type stage gives its result the class at once (first pass; `ClassFacts::
type_info_class`), Godot's `Object::cast_to<T>` among them (8,617 calls).

**Downcasts are not proven.** A value the flow types `B` whose own accesses or virtual calls
reach beyond `B` (offsets past its known size, slots past its table) is used as a more derived
class: it gets the one class of `B`'s subtree they fit when there is exactly one (counted,
`narrowed`), else no class (`downcasts`). A class whose vtable the image lacks (an abstract
base: `Shape` in the fixture) says nothing about slots.

**The second pass.** A function is processed again (with return and kind demand, PIPELINE.md)
when the flow gives a class to a virtual call's object or to a parameter or the result; the
other values' new classes change only the name of their declared structure and wait for a
rerun that happens anyway. The worker hands the type stage the (value, class) list
(`TypeContext::flow`; the class of the result as the entry for `Inst::NONE`): the values become
`likely` pointers whose views are the classes' layouts (after `this`, a stored vtable and a
`dynamic_cast`, before the lower bound of a value passed as `this`), a result whose returned
objects all derive from the result's class points to it (`make()` returning a `Rect` or a
`Circle` is `struct Shape *make(..)`), and the vcalls print through the class when the slot is
in the class's table. Rounds of reruns are not needed: the solve's rounds run on the records.

**`types.h`.** A field the flow gives a class is a pointer member over the same bytes:
`union { uint64_t f0x10_64; struct Square *f0x10_p; };` (on the class whose layout declares the
field; the join of what the flow says of the classes it is attributed from). The texts keep
the integer member and their casts (`v3 = (struct Square *)this->f0x10_64;`): which class
declares a field is known only once every text exists.

## 15. Cross references

Each function's sites (`fd_data::VcallSite`: site, class, vtable pointer offset, slot, resolved
target, printed argument slots) are indexed after the bottom-up pass (`VcallIndex`, by caller and
by (class, offset, slot)). `xrefs.tsv` gets a row per site with a class: kind `vcall`, address
the class's vtable, target `Control::vf35` (`Multi::vf2_off40` through a secondary table); a
resolved site a `call` row. `fast-decomp xrefs FILE --function Control::vf35` lists, after the
direct callers, the sites that can reach the function (`from … vcall … (likely)`): for each slot
it holds in class `D`'s table at subobject `o`, the sites through that slot of a class of `D`'s
primary chain at `o`, and for `o ≠ 0` of the subobject's class and its chain at 0. A method's
header lists up to 8 of them (` * virtual caller (likely): Derived::put(long) at 0x1330, through
Derived::vf2 (vf2_get)`): known only after every function ran, they are added by the sink at the
end of the run (`Sink::annotate`); `decompile` of one function does not show them.

## 16. Constructors and destructors

A vtable store prints through the layout (`this->vt = (void *)&vtable_Label;`), base
constructor calls by their derived names (`Base__Base(this)`), and the header's
` * constructor candidate of Label [likely: installs, after-alloc]` line is part 1's.

## 17. Validity

- The AST check (EMIT.md section 7) is unaffected by construction (printing only) and stays at
  zero failures (selfcheck below).
- `fd-pipeline/tests/classes.rs`: the C++ fixture `classes_fixture.cpp` (single and multiple
  inheritance, overrides, calls through `this`, a base pointer and a secondary base, an object
  constructed inline, constructors and destructors) built with and without RTTI: the expected
  texts (structural), `types.h` compiled with `-Wall -Werror`, the same output for 1 and 4
  threads, and the typed texts compiled against the prelude and `types.h` and run against the
  untyped ones on objects in an arena whose vtable pointers point to recording functions:
  results, memory and the log of virtual calls (slot, receiver) equal.
- `fd-analysis/tests/classes.rs`: `this` typing, the conflict rule, stored vtables, recognition
  with and without a class, proven receivers and the barriers that cancel them, the merge's class
  rule. `fd-emit/tests/shapes.rs`: every printed form, AST-checked.

## 18. Measured

Counters (`fast-decomp bench --jobs 6`; `class_types` of `--json`):

| Binary | typed `this` | class views | layouts with fields / fields | moved to a base / copied to a subobject / beyond a known size | virtual calls: with class / proven | printed through the class / generic | argument lists redone (functions) |
| --- | ---: | ---: | --- | --- | --- | --- | --- |
| `big/godot-win64.exe` | 49,176 | 74,401 | 7,682 / 74,362 | 34,357 / 4,652 / 1,945 | 53,637: 4,822 / 0 | 1,890 / 35,899 | 1,213 sites (917) |
| `big/openttd-msvc.exe` | 5,852 | 9,805 | 653 / 4,734 | 3,653 / 0 / 428 | 7,262: 832 / 0 | 809 / 6,665 | 330 sites (311) |

Most virtual calls go through an object that is not `this` (a parameter, a field): their class
is unknown, they print `VCALL`. The calls printed neither way are calls of a slot read into a
variable first (`v5 = (uint64_t)this->vt->vf34; … ((fn_t)v5)(this)`: gcc's speculative
devirtualization compares the slot with a known function). No receiver was proven in the two
optimized programs (the compilers devirtualize those calls themselves); the IR tests cover the
rule. Argument lists: of the class-known sites whose implementations all have summaries,
Godot 3,549 agreed with the union of the implementations' parameters and 1,213 did not
(OpenTTD 429 / 330); their 917 functions (311) are reprocessed in the second pass: 1.9 s of
thread time on Godot (about 2 % of the function phase), 94 ms on OpenTTD (0.6 %). Measured
before deciding; a pass over every function with a virtual call (22,612 on Godot) was not
considered further.

**Layouts against DWARF** (`scripts/class_layouts.py BIN EXPORT`, `readelf --debug-dump=info`;
`tests/classes_fixture.cpp`, `corpus/small/cpp.cpp` and `scripts/twenty_classes.cpp`, 21
classes in a game-object shape with two secondary interfaces, `g++ -g -O2`, with and without
RTTI; own fields of each class against the members the class itself declares):

| Binary | classes | own fields | exact | inside a member | owner: a base's member | owner: a derived class's | wrong | beyond the size |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fixture (RTTI / none) | 5 / 5 | 7 / 8 | 7 / 7 | 0 / 0 | 0 / 1 | 0 / 0 | 0 / 0 | 0 / 0 |
| `cpp.cpp` | 3 | 3 | 3 | 0 | 0 | 0 | 0 | 0 |
| twenty classes (RTTI / none) | 21 / 21 | 89 / 88 | 44 / 44 | 25 / 25 | 3 / 5 | 12 / 9 | 5 / 5 | 8 / 6 |

79 % of the recovered fields are exact or inside a member. Every "derived class's" field is
Itanium's tail-padding reuse (section 13): `Spatial` is 88 bytes with its data ending at 0x54,
and `Entity`, `Camera` and `Light` place their first members at 0x54, so the size rule gives them
to `Spatial` (and its structure grows to 92 bytes: beyond its size). A base's *data* size instead
of its object size would fix it; neither image says it. The "base's member" fields are the
copies kept in a class for a secondary base (intended) and, without RTTI, a secondary base the
model does not know. The wrong ones are compiler-merged accesses (two adjacent members stored as
one word), none in padding. Sizes agree with DWARF for every class with a vtable.

**`this` against node's symbols** (`big/node`, unstripped, no RTTI): of 11,102 functions with a
class-typed `this` and a qualified C++ name, the class is the symbol's for 10,333 (93.1 %), a
base of it for 151 (115 at another offset: non-virtual thunks, which do receive the secondary
base), not in the model for 150, unrelated for 468: 367 from one false vtable (V8's
`kOpcodeHandlers`, a table of 256 member-function pointers in read-only data that fd-data takes
for a vtable), 73 a return slot (a method returning a class by value has its result's address in
`rdi`, passed to that class's constructor: typed, no longer named `this`), 24 thunks whose base
link the model lacks, 2 integer constants read as one-slot vtables, 2 others.

**Against the sources, by hand** (Godot 4.3-stable and OpenTTD 14.1 headers; offsets worked out
from the members). OpenTTD, 10 classes (`Window`, `Vehicle`, `Train`, `RoadVehicle`,
`BaseStation`, `Station`, `Blitter_32bppAnim`, `VideoDriver`, `ScriptInstance`,
`NetworkTCPSocketHandler`): all good (`Window`'s 38 fields are 24 of its 25 members; `Vehicle`'s
split from `BaseConsist` exact; `Station`'s `goods[64]` array not recovered, as expected).
Godot, before the return-slot rule: good from `Viewport` down the GUI chain (`Viewport`,
`Window`, `Label`, `Button`, `BaseButton`: members where the source puts them, `GDVIRTUAL`
triples at their stride), partly right for `Node`, `CanvasItem`, `Control` (exact tails, wrong
starts), wrong at the root (`Object`, `RefCounted`, `Resource`, `Node2D`): the return slots taken
for `this` (fixed: `Object` 394 → 109 own fields, constant stores into `this->vt` 3,048 → 18) and a
field straddling a size that chained the macro on (fixed: a straddler extends the macro, the
fields after it go beyond the size). Still wrong: `CanvasItem`'s size (1,352 bytes, from a
derived class's allocation) is larger than `Node2D`'s (1,272), so `Node2D`'s members are
`CanvasItem`'s. Virtual calls: 13 Godot and 16 OpenTTD functions with class-typed calls, every
slot the method the source calls there (`Control::get_combined_minimum_size` calls
`get_minimum_size` as `this->vt->vf90(this)`, `Window::popup` five calls, OpenTTD's
`Window::Close` `OnFocusLost(true)` as `vf16(this, 1)`, MSVC's reversed order of overloaded
virtuals included).

**Text** (`scripts/noise.py` on single-file exports, `main` → this package):

| Binary | raw `((fn_t)*(uint64_u *)(*(uint64_u *)` calls | through the class / generic | `p->field` | raw accesses | casts | declaration bytes |
| --- | --- | --- | --- | --- | --- | --- |
| `small/cpp-gcc-O2` | 5 → 0 | 0 / 5 | 111 → 110 | 129 → 118 | 370 → 370 | 6,012 → 6,706 |
| `big/openttd-msvc.exe` | 2,689 → 12 | 809 / 6,665 | 339,373 → 331,798 | 263,470 → 252,050 | 423,193 → 430,699 | 7,835,749 → 7,793,256 |
| `big/godot-win64.exe` | 15,374 → 2,142 | 1,834 / 35,955 | 1,629,727 → 1,544,487 | 2,016,930 → 1,988,751 | 3,501,756 → 3,543,979 | 44,509,916 → 44,653,387 |
| `big/node` | 11,552 → 357 | 1,507 / 19,086 | 1,239,308 → 1,218,916 | 1,207,281 → 1,177,433 | 2,575,278 → 2,606,319 | 27,507,535 → 29,959,421 |

(Before the return-slot rule for Godot and node.) Fewer field accesses: a field of a class
overlapping a vtable pointer is none, and values that used to have one function's structure now
have a class whose fields may be elsewhere. More casts: `(uint64_t)this->vt->vf34` and
`(struct Base *)` upcasts. `types.h` does not shrink: the class section (every class's vtable
type and macro) replaces nothing in it, the per-function texts' declarations shrink (Godot's
directory export 20 MB smaller).

**Cost** (`fast-decomp bench --jobs 6`, through `tools/heavy -m 6G`, two alternating pairs
against `main`, machine at load 1.5 to 3): Godot process CPU time of the function phase
88.0–89.9 s → 91.4–91.9 s (+3 %), its wall time 15.2–15.5 s → 15.8 s, peak RSS 1,049–1,108 MB →
1,020–1,024 MB (within the noise); OpenTTD 14.7–15.8 s → 15.5–15.6 s CPU, 314–321 → 323–324 MB.
The class types are built once (milliseconds); the second pass grows by 917 functions on Godot.

**Validity.** `fast-decomp selfcheck`: 0 failures on the 6 x86-64 binaries of `small/` and the
11 of `bin/`, and on 20,000-function samples of Godot and OpenTTD; node's sample has the 2
failures `main` has too (an AST difference in `RecordVirtualExternalStringDetails`, a
structuring condition in ICU's `doLoadFromCommonData`). OpenTTD exported with 1 and 6 threads:
112,723 files identical.

## 19. Limits

- Only the receivers whose class the type stage knows print through the class (`this`, objects
  built here, values passed to methods): 9 % of Godot's virtual calls, 11 % of OpenTTD's. A
  parameter or a field holding an object stays generic.
- Without RTTI, a secondary base the model does not find is no overlay: its vtable pointer is
  an ordinary field, its calls generic.
- Tail-padding reuse attributes a derived class's first members to its base (section 18).
- A wrong `likely` size (an abstract class's size from a derived class's allocation: Godot's
  `CanvasItem`) gives a derived class's members to the base.
- Pointer fields whose pointee is a class are not typed (`Window::parent`): calls through them
  stay generic.
- A return slot passed to a constructor, a false vtable (a table of member-function pointers):
  wrong classes, measured on node.
- A method's object passed to a base method that the text calls with a prototype in scope
  gets a cast to the base (`this_cast`); other pointer mismatches between structures are
  `types.h` and the texts' own (TYPES.md).
- Virtual callers in headers need a run over the whole program (`decompile` of one function
  has none); so do the argument lists from the implementations.
- Multiple-inheritance downcasts (`static_cast` from a secondary base back to the class)
  print as pointer arithmetic, not as class casts.
