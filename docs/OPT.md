# fd-opt: SSA construction and simplification

`fd-opt` takes the register-form IR a lifter writes ([IR.md](IR.md)), puts it in SSA form and
simplifies it to a fixpoint. Every rewrite is an equivalence of the IR semantics (IR.md section 8), under
the premises of [DESIGN.md](DESIGN.md) where stated. The crate is ISA-neutral: everything it knows about
registers comes from the function's `IsaDesc` and its sites.

Code: `crates/fd-opt/src/` (`ssa.rs` construction, `params.rs` redundant parameters, `simplify/` the
rules by family, `equiv.rs` equivalence checking, `gen.rs` random programs).

```rust
let mut scratch = OptScratch::new();                 // one per worker thread, reused for every function
let stats: OptStats = fd_opt::optimize(&mut func, &mut scratch);   // SSA form, simplified, compacted
// or the steps:  build_ssa(&mut func, &mut scratch.ssa);  simplify(&mut func, &mut scratch.simplify);
```

`OptStats` has the instruction and block counts before and after, and `SimplifyStats`: rounds, visits,
runs of each phase, rewrites applied by `RuleKind` (`const-fold algebra width compare select division cse
dce param control-flow trap`). In steady state nothing is allocated (measured, see below).

## 1. SSA construction (`build_ssa`)

The algorithm is Braun, Buchwald, Hack, Leißa, Mallon, Zwinkau, "Simple and Efficient Construction of
Static Single Assignment Form" (2013), adapted to a control-flow graph that is complete beforehand and to
block parameters. It works in place and produces exactly what IR.md section 4 asks for.

1. **Prepare.** Compute the CFG; remove unreachable blocks; if the entry has predecessors, put a new
   entry block in front (entry values cannot live in a merge block). Collect the set of registers any
   instruction writes (`SetReg`, the write sets of calls and unknown effects).
2. **Fill** the blocks in reverse postorder. A table holds, per block, the current definition of each
   register (`blocks × registers` 32-bit entries, a row reset when its block is filled; no hashing).
   - `SetReg r, v`: the row entry becomes `v`; the instruction is removed.
   - `GetReg r`: replaced by `read(block, r)`; a forwarding table maps the removed instruction to the
     value and every later operand is resolved through it.
   - A site instruction (`Call`, `Unknown`, `Return`, `TailCall`, `IndirectJump`) gets `read(block, r)`
     for each register of its read list appended to its operands. For `Call`/`Unknown`, every register
     of the write set then gets a *pending projection* entry in the row: the `CallDef`/`EffectDef` is
     created only when something reads it, directly after the instruction.
3. **`read(block, r)`**, without recursion (pending merges are kept on an explicit stack):
   - a register nothing writes is its `EntryReg`, wherever it is read (callee-saved registers, unused
     vector registers: no walk at all);
   - defined in the block's row: that value (materialising a pending projection);
   - block not *sealed* (a predecessor is not filled yet: a loop header): a new parameter, completed when
     the block is sealed;
   - no predecessor: `EntryReg r`, created in the entry block;
   - one predecessor: the value there (every block walked through remembers the answer, so each
     (block, register) pair is resolved once);
   - several predecessors: read each one. If they agree, that value, and no parameter is created. If
     they differ, a parameter with those values as edge arguments. If the walk comes back to the block
     while its predecessors are being read (a loop through a sealed merge), the parameter is created at
     that moment, and removed again if it turns out to receive one value and itself.
4. **Sealing.** When the last predecessor of a block is filled, its waiting parameters are completed in
   the order they were created, before anything else can add a parameter to the block. That ordering is
   what keeps the arguments of an edge aligned with the parameters of its target, since arguments can
   only be appended.
5. **Redundant parameters.** A parameter removed after it was handed out leaves stale operands behind;
   a parameter can also become redundant after it was completed, and sets of parameters that only
   receive each other and one outside value (irreducible loops) are redundant without any single one
   being trivial. Braun's Algorithm 5 handles all of it: strongly connected components of the "receives"
   graph in topological order; a component with one outside value is replaced by it; one with several
   is searched again without the members that touch the outside (to depth 8). Only parameters that
   receive another parameter and at most one other value take part; the rest are settled when they are
   created. Removal is in bulk, then the instructions that name a parameter (recorded during filling)
   have their operands resolved.

**In place or into a second function?** In place. Measured on generated functions of 500 to 50,000
instructions: simplifying a compacted copy of the SSA form instead of the in-place result is 12 to 43 ns
per input instruction faster (5 to 12 %), and that explicit compaction costs 17 to 40 ns per input
instruction, so the two cancel. A builder that copies would pay most of a compaction (every kept
instruction, every edge and site) to gain the same density; it was not built. On lifted x86 the question
is weaker still: the lifter already reuses values inside a block, so construction removes only 10 to 20 %
of the instructions and adds parameters and projections. `optimize` compacts once, at the end.

Unreachable blocks are removed. The input must be a register-form function the verifier accepts.

## 2. Simplification (`simplify`)

A worklist over SSA form with exact use counts (`fd_ir::Uses`), plus four phases that need the whole
function, repeated until nothing changes:

```
round:  seed the worklist
        repeat:  drain the worklist (rules below, dead code)
                 control-flow phase   (when an edge changed or a block emptied)
                 parameter phase      (when an edge argument changed or a parameter lost its last use)
                 conditions over parameters, common subexpressions (when anything changed since their last run)
        until the worklist is empty and no phase is pending
until a round changes nothing
```

**Fixpoint and idempotence.** Each instruction records when it last changed (its contents, an operand,
or a use count dropping to one or zero) and when it was last visited. The first round visits everything.
A later round visits an instruction only if something it is computed from, transitively, changed since
its last visit, plus the few instructions whose rules also look at their block neighbours (divisions,
`TrapIf`). A visit is a function of exactly that cone (known bits are a stateless walk of fixed depth for
this reason), so a skipped instruction would have been kept. The last round changes nothing, which makes
`simplify(simplify(f)) = simplify(f)`; the tests check it on every random program and on lifted corpus
functions, also after compaction renumbers the function (no rule depends on instruction ids).

### Rules

Constants that fit 64 bits are meant where a rule computes a new constant; identities with 0 and all-ones
hold at every width. "Scalar" excludes lane-wise instructions. `c`, `c1`, `k` are constants.

**Constant folding** (`const-fold`)

| Rule | Side condition |
| --- | --- |
| a pure operation on constants → its value, through `fd_ir::eval` / `eval_small` | the evaluation does not trap (a trapping division is left alone). `Undef` is not a constant |
| `and or xor shl lshr ashr mul` with a constant operand and every result bit known → the constant | scalar, ≤ 64 bits (`(x << 8) & 0xff`, `undef & 0`) |

**Arithmetic and bitwise** (`algebra`). Canonical forms: constants on the right; `x - c` is `x + (-c)`;
`x * 2^k` is `x << k`; `x ^ -1` is `not x`; `x + x` is `x << 1`.

| Rule | Side condition |
| --- | --- |
| `x + 0`, `x - 0` → `x`; `x - x` → 0; `0 - x` → `neg x` | also lane-wise for the first three |
| `(x + c1) + c` → `x + (c1 + c)`; `(c1 - x) + c` → `(c1 + c) - x`; `c1 - (x + c2)` → `(c1 - c2) - x` | this is what folds `rsp - 8 + 16` |
| `x + (-y)` → `x - y`; `(-x) + y` → `y - x`; `x - (-y)` → `x + y` | |
| `x + (y - x)` → `y`; `(x + y) - x` → `y`; `(x + y) - y` → `x`; `x - (x + y)` → `-y`; `x - (x - y)` → `y` | |
| `(not x) + 1` → `-x`; `not (x + -1)` → `-x`; `not (-x)` → `x + -1`; `not (x ^ c)` → `x ^ ~c` | |
| `-(-x)` → `x`; `not (not x)` → `x`; `-(x - y)` → `y - x`; `-(x * c)` → `x * -c`; `-(zext b)` → `sext b` | `b` is 1 bit wide (`sbb r, r`) |
| `x + x * c`, `x + (x << k)` → `x * (c + 1)`; `x * c - x`, `(x << k) - x` → `x * (c - 1)` | the forms `lea` produces |
| `x * 0` → 0; `x * 1` → `x`; `x * -1` → `-x`; `(x * c1) * c`, `(x << k) * c`, `(-x) * c` → one multiplication | |
| `x & x`, `x \| x` → `x`; `x ^ x` → 0; `x & 0` → 0; `x & -1`, `x \| 0`, `x ^ 0` → `x`; `x \| -1` → -1 | any width, any lane |
| `x & ~x` → 0; `x \| ~x`, `x ^ ~x` → -1; `~x ^ ~y` → `x ^ y`; `x & (x \| y)`, `x \| (x & y)` → `x` | |
| `~x & ~y` → `~(x \| y)`; `~x \| ~y` → `~(x & y)` | both complements have no other use (one instruction less) |
| `(x op c1) op c` → `x op (c1 op c)` for `and or xor`; `(~x) ^ c` → `x ^ ~c` | |
| `x & c` → `x` | every bit of `x` outside `c` is known zero |
| `x \| c` → `x` | every bit of `c` is known one in `x` |
| `sext(x) & c` → `zext(x) & c` (→ `zext x` when `c` is the mask of `x`'s width) | `c` has no bit above `x`'s width |
| `(zext(h) << n) \| zext(l)` → `concat h, l` | `l` has `n` bits and `h` the rest |

**Shifts and rotates** (`algebra`)

| Rule | Side condition |
| --- | --- |
| shift by 0 → `x`; `shl`/`lshr` by ≥ width → 0; `ashr` by ≥ width → `ashr x, width - 1` | constant count |
| two shifts of the same kind by constants → one (0 when the sum reaches the width; `ashr` saturates) | |
| `(x << c) >>u c` → `x & (mask >> c)`; `(x >>u c) << c` → `x & ~(2^c - 1)` | same `c` |
| `(x << c) >>s c` → `sext(trunc x)` | `width - c` is 8, 16 or 32 |
| `x >>s c` → `x >>u c` | the sign bit of `x` is known zero |
| `(x * c1) << c` → `x * (c1 << c)`; `(x /u d) >>u c` → `x /u (d << c)` | `d << c` does not overflow |
| rotate by a multiple of the width → `x`; two rotates of the same kind → one; 16-bit rotate by 8 → `bswap` | |
| `bswap(bswap x)` → `x` | |

**Width changes** (`width`). `extract x, 0` is spelled `trunc x`. `zext(trunc x)` back to the width of
`x` is kept as it is (it is how a 32-bit register write reads) unless the cleared bits are known zero.

| Rule | Side condition |
| --- | --- |
| `zext(zext x)`, `sext(sext x)` → one extension; `sext(zext x)` → `zext x`; `sext x` → `zext x` | the last: sign bit of `x` known zero |
| `zext(trunc x)` → `x` | same width as `x`, the bits cut off known zero |
| *slice*: bits `lo..lo+w` of `v` (an `extract` or `trunc`) are taken from further up when `v` is: `trunc`, `extract` (offsets add); `zext`/`sext` (inside the source: the source; above a `zext`: 0; reaching past the source from bit 0: a narrower extension); `concat` (one half); `insert` (inside the field: the part; clear of it: the base); `shl`/`lshr`/`ashr` by a constant (only when the slice holds operand bits, or only shifted-in zeros); `and`/`or`/`xor` with a constant that keeps (or clears) the whole slice | a slice that straddles two sources stays |
| `extract x, width-1` of 1 bit → `x <s 0` | |
| `extract(zext(x) * zext(y), n)` → `mulhiu x, y`; with `sext`: `mulhis` | the product is `2n` bits wide, `x` and `y` `n` bits; one factor may be a constant the extension can produce |
| `trunc(a op b)` → the operation at the narrow width, for `add sub mul and or xor`, and `shl` by a constant | each operand is a constant or an extension from exactly that width; the wide operation has no other use |
| `insert b, p, lo` → `p` (whole width); → `b` (`p` is that slice of `b`); over an earlier insert of a field it covers → one insert | |
| `insert b, p, 0` → `zext p` | `b` is zero above the field (constant 0, a `zext` of no more bits, or known bits) |
| `insert(zext l, h, bits(l))` → `concat h, l` | the two halves fill the width |
| `concat 0, l` → `zext l`; `concat (l >>s w-1), l` → `sext l`; `concat` of two adjacent slices of one value → that slice | |

**Comparisons and flags** (`compare`). Constants on the right; a non-strict comparison with a constant
becomes strict (`x <=u 9` is `x <u 10`).

| Rule | Side condition |
| --- | --- |
| `cc(x, x)` → constant; `x <u 0`, `x >=u 0`, `x >u max`, `x <s min`, … → constant; `x <u 1` → `x == 0`; `x >u 0` → `x != 0` | |
| `cc(zext a, zext b)` → `cc'(a, b)`; `cc(sext a, sext b)` → `cc(a, b)` | same source width; a signed predicate on zero extensions becomes the unsigned one |
| `cc(zext x, c)`, `cc(sext x, c)` → the comparison at the width of `x` | `c` is a value the extension can produce; otherwise the result is a constant (for `sext`: `eq`/`ne` only) |
| `(x - y) == 0`, `(x ^ y) == 0` → `x == y`; `(x + k) == c` → `x == c - k`; `(x ^ k) == c` → `x == c ^ k`; `(x & sign) == 0` → `x >=s 0` | `eq` and `ne` only |
| a comparison decided by known bits: a bit known to differ (`eq`/`ne`); disjoint unsigned ranges; signed when both sign bits are known | |
| 1-bit `x != 0`, `x == 1` → `x`; `x == 0`, `x != 1` → `not x`; `x != y` → `x ^ y`; `x == y` → `not (x ^ y)` | |
| `not (icmp cc a, b)` → the inverse predicate; same for `fcmp` | |
| `subborrow(a, b, 0)` → `a <u b`; `subborrow(a, b, 1)` → `a <=u b` | constant borrow in |
| `suboverflow(a, 0, 0)`, `suboverflow(a, a, 0)`, `addoverflow(a, 0, 0)` → 0 | |
| `addcarry(a, k, 0)` → `a >u ~k`; `addcarry(a, k, 1)` → `a >=u ~k` | constant `k` |
| **flag formulas**: a 1-bit expression of `and or xor not`, 1-bit `eq`/`ne`, `select` and constants over comparisons of one operand pair → the single predicate (or constant) with the same truth table | see below |
| **flags through parameters**: such an expression over at least two 1-bit parameters of its block is computed in each predecessor from the arguments passed, and passed as one parameter | the parameters and the inner nodes have no other use; no self-loop (section "Flags") |

*Flag formulas.* The expression is evaluated over every outcome an operand pair `(a, b)` can have, and
the resulting truth table is looked up among the predicates. For integers the outcomes are "equal", and
"different" with each combination of three facts: `a <u b` (C), `a <s b` (S), the sign of the wrapped
difference `a - b` (N); nine rows. The leaves are `icmp cc a, b` (and with swapped operands), `subborrow`
(C; with borrow in, C or equal), `suboverflow(a, b, 0)` (N xor S), and tests of the difference against
zero, `(a - b) == 0` and `(a - b) <s 0` (N), where the difference may be spelled `a + (-k)` for a constant
`b = k`. With `b = 0` only three rows are possible (no borrow, no overflow). Treating impossible rows as
possible can only make fewer expressions match, never a wrong one. For floats the outcomes are less,
equal, greater, unordered, and the fourteen `FloatCC` predicates are subsets of them. Examples: `ZF |
(SF ^ OF)` → `sle`; `!CF & !ZF` → `ugt`; after `ucomis`, `ZF | CF` → `fcmp.ule`, `!ZF | PF` →
`fcmp.une`, `ZF & !PF` → `fcmp.oeq`. A formula that is not one predicate (`OF` alone, flags of two
compares) stays.

*Flags through parameters.* When `jl` and `jle` test one `cmp` from different blocks, or the flags of a
`cmp` reach a `jcc` through a merge, the condition reads parameters and no rule can name the compared
values. Computing the formula at the end of each predecessor puts it next to its `cmp`, where the rule
above applies. The rewrite removes at least one parameter each time, so it terminates; the operations
are pure and cannot trap, so computing them on every path out of a predecessor is unobservable.

**Select** (`select`)

| Rule | Side condition |
| --- | --- |
| `select c, x, x` → `x`; constant condition → that arm; `select (not c), x, y` → `select c, y, x` | the first also lane-wise |
| `select c, 1, 0` → `zext c` (or `c`); `select c, 0, 1` → `zext (not c)` | |
| 1-bit `select c, x, 0` → `c & x`; `select c, 1, y` → `c \| y` | |

**Division** (`division`)

| Rule | Side condition |
| --- | --- |
| `x / 1` → `x`; `x % 1` → 0; `x /u 2^k` → `x >>u k`; `x %u 2^k` → `x & (2^k - 1)`; `(x /u c1) /u c` → `x /u (c1·c)` (0 when the product overflows) | constant divisors, non-zero |
| `x - (x / c) * c`, `x + (x / c) * (-c)` → `x % c` (the product may be a shift) | signed: `c` is not -1 |
| `zext(x) /u zext(y)` → `zext(x /u y)`, same for `%u`, and with a constant divisor that fits | the wide and the narrow division trap for the same inputs (`y = 0`) |
| `sext(x) /s sext(y)` → `sext(x /s y)`, same for `%s` | `MIN / -1` must be excluded, where the narrow division traps and the wide one does not: the divisor is a constant other than -1, or a zero extension from fewer bits, or known bits exclude it, or a narrow division of the same operands executes earlier in the block |
| `trapif.de (sext(trunc q) != q)` after `q = sext(a) /s sext(b)` → removed, with a narrow `a /s b` placed before the first wide division or remainder of those operands | only unobservable instructions between that point and the check. Together the wide division (traps for `b = 0`) and the check (`MIN / -1`) trap exactly when the narrow division does. This is `cqo; idiv` |
| a division by a constant from its multiply-high sequence → `udiv` / `sdiv` | the multiplier and shift are proven exact for every input, see below |
| `(x + bias) >>s k` → `x /s 2^k`; `((x + bias) & (2^k - 1)) - bias`, `x - ((x + bias) & -2^k)` → `x %s 2^k` | `bias` is `(x >>s w-1) >>u (w-k)`, `(x >>s w-1) & (2^k - 1)`, `x >>u w-1` for `k = 1`, or the sum is `x <s 0 ? x + (2^k - 1) : x`; `1 ≤ k ≤ w - 2` |

*Division by constants.* The matcher describes a value as `floor(X · m / 2^s)` for some `x`, read
signed or unsigned, following what compilers put between the multiplication and the quotient:
`mulhiu`/`mulhis` by a constant; a multiplication of an extended `x` that cannot wrap; right shifts;
`trunc`/`extract`; `mulhis(x, c) + x` for a negative `c`; the add-back form `t + ((x - t) >>u 1)` for a
multiplier one bit too wide. It tracks how many low bits of the value are exact and what is above them,
and uses the range of the exact result to decide whether the value *is* that number. Then:

- unsigned: with `d = ceil(2^s / m)` and `e = m·d - 2^s`, writing `x = q·d + r`, the value is
  `floor(x / d)` for every `x ≤ max` exactly when `q·e + r·m < 2^s` at `(max / d, max % d)` and at
  `(max / d - 1, d - 1)`. Both are checked in 128-bit arithmetic; any overflow rejects.
- signed: the same for `0 ≤ x < 2^(w-1)`; for negative `x`, `floor(x·m / 2^s) + 1 = trunc(x / d)` exactly
  when `0 < q·e + r·m ≤ 2^s` for `|x| ≤ 2^(w-1)`, which needs `e > 0`. The `+ 1` must be there as
  `t - (z >>s w-1)` or `t + (z >>u w-1)`, with `z` a value that is negative exactly when `x` is; the
  reversed subtraction gives division by `-d`.

A sequence that fails the proof (a wrong multiplier, a multiplier exact for 32-bit inputs applied to 64
bits) stays as multiplications and shifts. Not recognised: negative multipliers other than the `+ x`
form, and products wider than 64 bits other than `mulhiu`/`mulhis` (a 128-bit product is first turned
into one by the width rule above).

**Dead code** (`dce`): an unused instruction is removed when `Function::is_removable_when_unused` says
so; an unused `Load` (premise P7); an unused division whose divisor is known non-zero (and, signed, not
`MIN / -1`), or that traps only when another division of the same operands does: one earlier in the
block, or one later with only unobservable instructions in between.

**Block parameters** (`param`): a parameter that receives one value (and itself) is that value; the
component search of section 1 for sets of parameters; an unused parameter is removed with its arguments.

**Common subexpressions** (`cse`): one walk of the dominator tree with a hash table of pure instructions;
an instruction equal to a dominating one is replaced by it. Operands of commutative *integer* operations
match in either order; float operands never do (NaN results depend on operand order); `Undef`s are never
merged; nothing that reads state takes part. A division merges into an identical dominating one (which
has not trapped).

**Control flow** (`control-flow`, `trap`)

| Rule | Side condition |
| --- | --- |
| `branch` on a constant, or with identical edges → `jump`; `branch (not c), A, B` → `branch c, B, A` | identical: same target and arguments |
| `switch` on a constant, or with all edges identical → `jump` | |
| unreachable blocks are removed | |
| a block is appended to its only predecessor | that predecessor ends in a `jump` to it; parameters become the arguments |
| edges into a block that only jumps on are redirected to where it jumps | the jump passes no arguments; not the entry, not a self-loop |
| `trapif` on constant 0 → removed; on constant 1 → `trap`, the rest of the block deleted | |

Provenance: a rewritten instruction keeps its address; an instruction a rule creates gets the address of
the instruction the rule was applied to.

### Known bits

`known_bits(value)`: for a value of at most 64 bits, a mask of bits known 0 and one of bits known 1,
looked up through scalar pure operations to depth 6 (`and or xor not add sub neg mul mulhiu udiv urem
umin umax`, shifts and rotates, extensions, `trunc extract insert concat select clz ctz popcnt bswap`);
parameters, loads, register values and wider values are unknown. The adder is the usual carry-aware one
(checked exhaustively on 4-bit patterns). It has no memo: see "Fixpoint and idempotence".

## 3. Equivalence checking (`fd_opt::equiv`)

Validity check V3 as a module any crate's tests can use:

```rust
let mut checker = EquivChecker::new();
let options = EquivOptions { runs: 32, seed, step_limit: 20_000, scribble_skip, ..Default::default() };
checker.check(&before, &after, &options)?;       // Err(Mismatch { run, seed, scribble, difference })
```

Each run executes both functions (either form) in `fd_ir::Interp` on the same register state, the same
unknown memory (`Memory::new(seed)`) and the same `HashOracle`, and compares the traces with
`Trace::first_difference`. Odd runs use a scribbling oracle (calls write through their pointer-sized
snapshot values; put the stack pointer in `scribble_skip`). Register states are biased
(`edge_biased_state`): 0, ±1, sign bits and maxima of the 8/16/32/64-bit types, small numbers, powers of
two, copies of other registers, and one state in six draws from the extremes only, which makes pairs such
as "minimum divided by -1" common. When a side stops at the step limit only the events both sides
produced are compared. `EquivOptions::compare` takes the `TraceCompare` relaxations a later pass needs
(narrowed snapshots, removed stack stores). `check_run(…, seed, scribble, …)` reproduces one failing run.

`fd_opt::gen::Generator` produces random register-form functions for any ISA with four general registers
and four flags: sub-register reads and writes, flag formulas and fused comparisons feeding branches and
`setcc`/`cmov`, loads and stores, calls with sites, unknown effects, intrinsics, `Undef`s, trapping
divisions, wide divisions with and without their overflow check, multiply-high divisions (one in eight
with a wrong multiplier), carry chains, float and lane-wise operations; arbitrary control flow
(irreducible loops, unreachable blocks, jumps to the entry) in `Shape::Stress`, structured control flow in
`Shape::Lifted`.

Tests (`cargo test -p fd-opt`):

| Test | What |
| --- | --- |
| `tests/rules.rs` | every rule: text before, text expected after, and a case where its side condition fails; each case is also verified, compared on 64 states and checked to be a fixpoint |
| `tests/ssa.rs` | construction on text cases (entry values, snapshots, projections, merges, loops, an entry with predecessors, an irreducible loop) and 1,500 random programs |
| `tests/random.rs` | 3,600 random programs through `optimize`: verifier, V3 on 8 to 10 states, idempotence; every rule family must have fired |
| `tests/random.rs deep_sweep` (`--ignored`, release, `tools/heavy`) | `FD_OPT_SWEEP` programs (default 200,000), 24 states each. Last run: 200,000 programs, 4,800,000 runs (286,574 cut at the step limit), no violation, no difference, all idempotent; 201 s. `one_seed` with `FD_OPT_SEED` reproduces one program |
| `tests/corpus.rs` (`FD_CORPUS`) | every function range of six corpus binaries lifted with `fd-x86`: verifier, V3, idempotence |

Six deliberate mutations of the rules (a slice through shifted-in bits, a wrong predicate table, signed
narrowing without its check, accepting any multiplier, a trap moved across a store, common subexpressions
without dominance) are each caught by `tests/random.rs`.

## 4. Measurements

All on the shared 6-core development VM, one thread, CPU time of the thread (other agents were building;
figures moved by up to 30 % between runs).

### Lifted x86-64 functions

`cargo run --release -p fd-opt --example opt_corpus -- --check 8 --repeat 5 --slowest 5 FILE...` lifts
every function range (image hints, linear sweep) with `fd-x86`, optimizes, verifies, and compares with
the lifted function on 8 states (2 for godot).

| Binary | Functions | Machine instructions | IR per machine instruction: lifted / SSA / simplified | Construction, M machine instructions/s (M IR/s) | `optimize`, M machine instructions/s (M IR/s) | Verifier violations | V3 differences |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `sqlite-gcc-O2` | 1,633 | 220,945 | 3.43 / 3.11 / 2.40 | 4.29 (14.7) | 1.07 (3.6) | 0 | 0 in 13,064 runs |
| `sqlite-clang-O2` | 1,595 | 256,385 | 3.53 / 3.08 / 2.36 | 3.77 (13.3) | 1.04 (3.7) | 0 | 0 in 12,760 runs |
| `sqlite-pe-O2.exe` | 2,087 | 294,894 | 3.51 / 2.83 / 2.11 | 4.91 (17.2) | 1.10 (3.9) | 0 | 0 in 16,696 runs |
| `lua-gcc-O2` | 699 | 47,038 | 3.20 / 2.90 / 2.40 | 3.92 (12.5) | 1.18 (3.8) | 0 | 0 in 5,592 runs |
| `big/godot-win64.exe` (`tools/heavy`) | 140,998 | 19,788,553 | 3.18 / 3.03 / 2.27 | 5.11 (16.2) | 1.13 (3.6) | 0 | 0 in 281,996 runs |

About one run in eight stops at the step limit (4,000 instructions) and is compared up to there. A
function is simplified in 1.9 to 2.0 rounds on average. The slowest functions of godot: 49,974 machine
instructions in 102 ms, 87,567 in 100 ms, 49,097 in 91 ms, 57,429 in 73 ms, 41,433 in 63 ms; that is 1.1
to 2.0 µs per machine instruction against 0.9 on average, so large functions stay near-linear. (Before
`Simplifier::lost_use` got its present form the 87,567-instruction function took 497 ms: a
shared constant's ever-growing user list was walked each time it was down to one use.) The whole of
godot is 17.5 s of `optimize` on one core.

What the optimized IR consists of (sqlite-gcc-O2, 531,329 instructions): `calldef` 19 %, `param` 19 %,
`const` 13 %, `add` 9 %, `load` 9 %, `entryreg` 6 %, `store` 4 %, `icmp` 4 %, `branch` 4 %, `zext` 3 %,
`jump` 3 %, `trunc` 2 %, `call` 2 %, everything else 3 %. Call plumbing (`calldef`, `param`, `entryreg`)
is 44 % of the result: each call's snapshot reads fourteen candidate argument registers, which the
previous call clobbered, so they are that call's projections, and merges of paths with different calls
need a parameter for each. `fd-analysis` narrows snapshots; until then this is the volume, and it is
where construction and simplification spend most of their time on real code. Sub-register and flag
noise is small after simplification: on sqlite-gcc-O2, 300 `insert`, 219 `extract`, 564 `select`, 9
`trapif`, 1 `suboverflow`, 1 `addcarry` remain (real byte writes, `cmov`s, 128-bit divisions whose high
half is a real value).

### Generated functions

`cargo run --release -p fd-opt --example opt_bench`: functions from `Generator` in `Shape::Lifted` over
an x86-64-like register table (59 registers, System V-like ABI).

| Size (IR instructions) | Blocks | Construction, M input instructions/s | `optimize`, M input instructions/s | SSA / input | Output / input | Rounds | Visits per SSA instruction | Runs: control flow / parameters / CSE | Allocations |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 20 | 1 | 33.4 | 5.6 | 1.17 | 0.90 | 1.8 | 1.2 | 1.0 / 1.0 / 1.0 | 0 |
| 100 | 3 | 20.8 | 4.9 | 0.84 | 0.51 | 2.0 | 1.4 | 1.2 / 1.2 / 1.5 | 0 |
| 500 | 16 | 18.5 | 4.4 | 0.77 | 0.38 | 2.1 | 1.6 | 2.0 / 2.0 / 2.5 | 0 |
| 2,000 | 66 | 20.0 | 4.2 | 0.76 | 0.33 | 2.3 | 1.6 | 2.6 / 2.6 / 3.2 | 0 |
| 10,000 | 329 | 15.2 | 3.6 | 0.77 | 0.27 | 3.0 | 1.6 | 3.1 / 3.5 / 4.6 | 0 |
| 50,000 | 1,646 | 27.7 | 3.4 | 0.77 | 0.19 | 3.4 | 1.6 | 3.7 / 4.5 / 5.6 | 0 |
| 550,000 in 12,611 blocks | 12,611 | 13.2 | 2.3 | 0.77 | 0.20 | 4.0 | 1.6 | 5.0 / 7.0 / 7.5 | 0 |
| 42,000 in one block | 1 | 27.0 | 4.9 | 0.67 | 0.23 | 3.7 | 2.1 | 1.1 / 1.0 / 3.8 | 0 |

(One run; the construction column in particular moved between 13 and 50 M/s from run to run for the
multi-block sizes, and reached 138 M/s for the single block on a quiet machine.) The generated code is
deader than lifted code (a random register write is often overwritten unread), which is why the output
is a fifth to a half of the input here and 70 % on real functions. The number of phase runs grows with
the size of the function: each run is a wave of rewrites that enabled further ones.

The second pass over the same functions with the same `OptScratch` performs no allocation (counted with
a wrapping global allocator; column `allocs`). Memory: the function itself (IR.md, 36 bytes per
instruction plus pools) and for construction `4 × blocks × registers` bytes of definition table plus
4 bytes per instruction.

### Against the targets

The targets were 20 M instructions/s for construction and 5 M input instructions/s for `optimize`.
Construction reaches them only on straight-line code and small functions; on lifted functions it runs
at 12 to 17 M IR instructions/s and `optimize` at 3.6 to 3.9 M (1.0 to 1.2 M machine instructions/s; the
lifter itself does about 6 M machine instructions/s). Per-block and per-call work dominates real code (14 IR
instructions per block; a parameter or projection for every fourth instruction of the result). Levers not
used yet, with what profiling suggests they are worth: common subexpressions restricted to what changed
(the full pass runs about twice per function, 8 % of the time); the final compaction (7 %); `Uses::compute`
(5 %); and above all less plumbing in the input (a lifter-side liveness of call-clobbered registers, or
narrowing before simplification).

## 5. Limits

- Nothing here knows about the stack, calls or types: stack slots are not promoted (a `push`/`pop` pair
  stays a store and a load), snapshots are not narrowed, `rsp` arithmetic is only folded to
  `entry_rsp + c`, and a call's clobber set is taken as given. That is `fd-analysis`.
- Memory is never forwarded: two loads of one address are two values; only an unused load is removed (P7).
- Common subexpressions do not cross sibling blocks (no hoisting), so a constant used in two arms of a
  branch exists twice.
- A flag formula stays when its flags are parameters with another use (two different conditions tested
  after a merge), when it reaches the test through a self-loop, or when it mixes two compares.
- `x != y` next to `x == y` is kept as a second comparison (seen after `cmpxchg`), and `ne`/`eq` pairs are
  not merged into one value and its complement.
- Dead cycles through block parameters (a loop counter nothing reads) are not removed: dead code
  elimination is by use count. Construction does not create them; a later pass that drops readers can.
- Division by a constant is recognised in the forms listed; the overflow check of a signed wide division
  is recognised as `sext(trunc q) != q` only (what `fd-x86` emits).
- `select (x <s c+1), x, c` and similar are not turned into `smin`/`smax`; rotates are not recovered
  from shift pairs (compilers emit `rol`/`ror`).
- Known bits stop at parameters, so facts do not flow around loops.
- The component search for redundant parameters stops at depth 8, and `read` asserts fewer than 2^30
  instructions.
- Lane-wise instructions get constant folding, the bitwise identities and nothing else.
