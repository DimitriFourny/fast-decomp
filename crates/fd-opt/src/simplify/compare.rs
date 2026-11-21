//! Comparisons, the flag helpers, `select`, and flag formulas back to comparisons.
//!
//! A lifter computes a machine condition from flags: `ZF | (SF ^ OF)` after `cmp a, b` is "a is
//! less than or equal to b, signed". [`Simplifier::condition`] recognises any boolean
//! combination of comparisons of one operand pair by evaluating it over every outcome the pair
//! can have and looking the resulting truth table up among the predicates, instead of matching
//! shapes.
//!
//! Canonical forms: constants on the right; non-strict comparisons with a constant become
//! strict (`x <= 9` is `x < 10`); a 1-bit `ne`/`eq` is `xor`/`not xor`.

use fd_ir::{FloatCC, Inst, InstData, IntCC, Op, Sub, Ty};

use super::known::{Bits, mask};
use super::{Keep, Rewrite, Simplifier};

fn sign_extend(value: u64, bits: u32) -> i64 {
    ((value << (64 - bits)) as i64) >> (64 - bits)
}

const fn is_signed(cc: IntCC) -> bool {
    matches!(cc, IntCC::Slt | IntCC::Sle | IntCC::Sgt | IntCC::Sge)
}

/// The unsigned predicate with the same shape as a signed one.
const fn unsigned_of(cc: IntCC) -> IntCC {
    match cc {
        IntCC::Slt => IntCC::Ult,
        IntCC::Sle => IntCC::Ule,
        IntCC::Sgt => IntCC::Ugt,
        IntCC::Sge => IntCC::Uge,
        other => other,
    }
}

/// `cc(x, x)`.
const fn reflexive(cc: IntCC) -> bool {
    matches!(cc, IntCC::Eq | IntCC::Ule | IntCC::Uge | IntCC::Sle | IntCC::Sge)
}

// ---- outcome tables ----
//
// Integer pair (a, b): row 0 is "equal"; rows 1..=8 are "different" with the three facts
// C = a <u b, S = a <s b, N = sign of the wrapped difference a - b, numbered 1 + C + 2S + 4N.
// Not every row can occur for every pair; treating all as possible only makes fewer
// combinations match.
const INT_ALL: u16 = 0x1ff;
const Z: u16 = 0x001;
const C: u16 = 0b1_0101_0100;
const S: u16 = 0b1_1001_1000;
const N: u16 = 0b1_1110_0000;
/// With `b = 0`: no borrow, no overflow, so C is false and N equals S.
const INT_ZERO_RHS: u16 = Z | 1 << 1 | 1 << 7;

const fn int_table(cc: IntCC) -> u16 {
    match cc {
        IntCC::Eq => Z,
        IntCC::Ne => INT_ALL & !Z,
        IntCC::Ult => C,
        IntCC::Uge => INT_ALL & !C,
        IntCC::Ule => C | Z,
        IntCC::Ugt => INT_ALL & !(C | Z),
        IntCC::Slt => S,
        IntCC::Sge => INT_ALL & !S,
        IntCC::Sle => S | Z,
        IntCC::Sgt => INT_ALL & !(S | Z),
    }
}

/// The order in which a truth table is looked up: the plainest spelling first.
const INT_ORDER: [IntCC; 10] = [
    IntCC::Eq,
    IntCC::Ne,
    IntCC::Ult,
    IntCC::Uge,
    IntCC::Ugt,
    IntCC::Ule,
    IntCC::Slt,
    IntCC::Sge,
    IntCC::Sgt,
    IntCC::Sle,
];

// Float pair: bit 0 less, bit 1 equal, bit 2 greater, bit 3 unordered.
const FLOAT_ALL: u16 = 0xf;

const fn float_table(cc: FloatCC) -> u16 {
    const LT: u16 = 1;
    const EQ: u16 = 2;
    const GT: u16 = 4;
    const UN: u16 = 8;
    match cc {
        FloatCC::Oeq => EQ,
        FloatCC::Ogt => GT,
        FloatCC::Oge => GT | EQ,
        FloatCC::Olt => LT,
        FloatCC::Ole => LT | EQ,
        FloatCC::One => LT | GT,
        FloatCC::Ord => LT | EQ | GT,
        FloatCC::Uno => UN,
        FloatCC::Ueq => EQ | UN,
        FloatCC::Ugt => GT | UN,
        FloatCC::Uge => GT | EQ | UN,
        FloatCC::Ult => LT | UN,
        FloatCC::Ule => LT | EQ | UN,
        FloatCC::Une => LT | GT | UN,
    }
}

/// The table of `cc(b, a)` in terms of the pair `(a, b)`.
const fn float_swapped(table: u16) -> u16 {
    (table & 0b1010) | (table & 1) << 2 | (table & 4) >> 2
}

/// The second operand of the pair a condition is about: a value, or a constant by value (two
/// constant instructions of the same value are the same operand).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rhs {
    Value(Inst),
    Const(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Subject {
    float: bool,
    a: Inst,
    b: Rhs,
    /// Width of the operands.
    bits: u32,
}

/// Nodes a condition may have before the search gives up.
const CONDITION_BUDGET: u32 = 24;

impl Simplifier<'_> {
    pub(super) fn icmp(cc: IntCC, a: Inst, b: Inst) -> Rewrite {
        Rewrite::Data(InstData::binary(Op::ICmp, Sub::kind_only(cc as u8), Ty::I1, a, b, 0))
    }

    pub(super) fn fcmp(cc: FloatCC, a: Inst, b: Inst) -> Rewrite {
        Rewrite::Data(InstData::binary(Op::FCmp, Sub::kind_only(cc as u8), Ty::I1, a, b, 0))
    }

    fn boolean(value: bool) -> Rewrite {
        Rewrite::Data(InstData::konst(Ty::I1, u64::from(value)))
    }

    pub(super) fn comparison(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        if !data.lane().is_scalar() {
            return Keep;
        }
        let args = self.func.args(inst);
        if data.op == Op::ICmp {
            return self.integer_comparison(inst, data.int_cc(), args[0], args[1]);
        }
        let (a, b, carry) = (args[0], args[1], args[2]);
        let w = self.bits(a);
        let adds = matches!(data.op, Op::AddCarry | Op::AddOverflow);
        if adds && self.konst(a).is_some() && self.konst(b).is_none() {
            return Rewrite::Data(InstData::ternary(data.op, Sub::NONE, Ty::I1, b, a, carry));
        }
        let Some(carry_in) = self.konst(carry) else { return Keep };
        match data.op {
            // a - b - c borrows when a < b + c.
            Op::SubBorrow if carry_in == 0 => Self::icmp(IntCC::Ult, a, b),
            Op::SubBorrow => Self::icmp(IntCC::Ule, a, b),
            Op::SubOverflow if carry_in == 0 && (self.is_zero(b) || a == b) => Self::boolean(false),
            Op::AddOverflow if carry_in == 0 && self.is_zero(b) => Self::boolean(false),
            Op::AddCarry if w <= 64 => {
                // a + k + c carries when a > !k (c = 0) or a >= !k (c = 1).
                let Some(k) = self.konst(b) else { return Keep };
                let bound = self.make_const(inst, self.func.ty(a), !k & mask(w));
                Self::icmp(if carry_in == 0 { IntCC::Ugt } else { IntCC::Uge }, a, bound)
            }
            _ => Keep,
        }
    }

    fn integer_comparison(&mut self, inst: Inst, cc: IntCC, a: Inst, b: Inst) -> Rewrite {
        if a == b {
            return Self::boolean(reflexive(cc));
        }
        if self.konst(a).is_some() && self.konst(b).is_none() {
            return Self::icmp(cc.swapped(), b, a);
        }
        let ty = self.func.ty(a);
        let w = ty.bits();
        if w == 1 {
            return self.bit_comparison(inst, cc, a, b);
        }
        let equality = matches!(cc, IntCC::Eq | IntCC::Ne);
        // Both sides extended the same way from the same width.
        for extension in [Op::ZExt, Op::SExt] {
            if let (Some(x), Some(y)) = (self.unary(a, extension), self.unary(b, extension))
                && self.func.ty(x) == self.func.ty(y)
            {
                // Sign extension keeps both orders; zero extension makes every value
                // non-negative, so a signed comparison becomes the unsigned one.
                let cc = if extension == Op::ZExt { unsigned_of(cc) } else { cc };
                return Self::icmp(cc, x, y);
            }
        }
        if equality {
            // (x - y) == 0, (x ^ y) == 0
            if self.is_zero(b) {
                for op in [Op::Sub, Op::Xor] {
                    if let Some((x, y)) = self.binary(a, op) {
                        return Self::icmp(cc, x, y);
                    }
                }
            }
        }
        if w > 64 {
            return Keep;
        }
        let m = mask(w);
        let Some(c) = self.konst(b) else {
            return self.comparison_by_range(cc, a, b, w);
        };
        let sign = 1u64 << (w - 1);
        // Comparisons a constant decides or weakens.
        let decided = match cc {
            IntCC::Ult if c == 0 => Some(false),
            IntCC::Uge if c == 0 => Some(true),
            IntCC::Ugt if c == m => Some(false),
            IntCC::Ule if c == m => Some(true),
            IntCC::Slt if c == sign => Some(false),
            IntCC::Sge if c == sign => Some(true),
            IntCC::Sgt if c == sign - 1 => Some(false),
            IntCC::Sle if c == sign - 1 => Some(true),
            _ => None,
        };
        if let Some(value) = decided {
            return Self::boolean(value);
        }
        // Non-strict to strict: one spelling per test.
        let strict = match cc {
            IntCC::Ule => Some((IntCC::Ult, c.wrapping_add(1) & m)),
            IntCC::Uge => Some((IntCC::Ugt, c.wrapping_sub(1) & m)),
            IntCC::Sle => Some((IntCC::Slt, c.wrapping_add(1) & m)),
            IntCC::Sge => Some((IntCC::Sgt, c.wrapping_sub(1) & m)),
            _ => None,
        };
        if let Some((cc, bound)) = strict {
            let bound = self.make_const(inst, ty, bound);
            return Self::icmp(cc, a, bound);
        }
        // x <u 1 and x >u 0 are tests against zero.
        if cc == IntCC::Ult && c == 1 {
            let zero = self.make_const(inst, ty, 0);
            return Self::icmp(IntCC::Eq, a, zero);
        }
        if cc == IntCC::Ugt && c == 0 {
            return Self::icmp(IntCC::Ne, a, b);
        }
        if equality {
            // (x + k) == c, (x ^ k) == c
            if let Some((x, k)) = self.binary_const(a, Op::Add) {
                let moved = self.make_const(inst, ty, c.wrapping_sub(k) & m);
                return Self::icmp(cc, x, moved);
            }
            if let Some((x, k)) = self.binary_const(a, Op::Xor) {
                let moved = self.make_const(inst, ty, c ^ k);
                return Self::icmp(cc, x, moved);
            }
            // (x & sign) == 0 tests the sign.
            if c == 0
                && let Some((x, k)) = self.binary_const(a, Op::And)
                && k == sign
            {
                let zero = self.make_const(inst, ty, 0);
                return Self::icmp(if cc == IntCC::Eq { IntCC::Sge } else { IntCC::Slt }, x, zero);
            }
        }
        if let Some(rewrite) = self.comparison_of_extension(inst, cc, a, c, w) {
            return rewrite;
        }
        self.comparison_by_range(cc, a, b, w)
    }

    /// `cc(ext(x), c)`: the comparison at the width of `x`, or its constant result when `c` is
    /// not a value `ext(x)` can take.
    fn comparison_of_extension(&mut self, inst: Inst, cc: IntCC, a: Inst, c: u64, w: u32) -> Option<Rewrite> {
        let equality = matches!(cc, IntCC::Eq | IntCC::Ne);
        if let Some(x) = self.unary(a, Op::ZExt) {
            let n = self.bits(x);
            if c <= mask(n) {
                let narrow = self.make_const(inst, self.func.ty(x), c);
                return Some(Self::icmp(unsigned_of(cc), x, narrow));
            }
            // zext(x) is in [0, 2^n); c is above that range, or negative when read as signed.
            let negative = sign_extend(c, w) < 0;
            return Some(Self::boolean(match cc {
                IntCC::Eq => false,
                IntCC::Ne | IntCC::Ult | IntCC::Ule => true,
                IntCC::Ugt | IntCC::Uge => false,
                IntCC::Slt | IntCC::Sle => !negative,
                IntCC::Sgt | IntCC::Sge => negative,
            }));
        }
        if let Some(x) = self.unary(a, Op::SExt) {
            let n = self.bits(x);
            let narrow = c & mask(n);
            if sign_extend(narrow, n) == sign_extend(c, w) {
                let narrow = self.make_const(inst, self.func.ty(x), narrow);
                return Some(Self::icmp(cc, x, narrow));
            }
            if equality {
                return Some(Self::boolean(cc == IntCC::Ne));
            }
        }
        None
    }

    /// Decides a comparison from the known bits of its operands.
    fn comparison_by_range(&mut self, cc: IntCC, a: Inst, b: Inst, w: u32) -> Rewrite {
        let ka = self.known(a);
        if ka == Bits::unknown(w) && self.konst(b).is_none() {
            // Nothing is known about one side and the other is not a constant: the extremes a
            // constant could decide are handled before this.
            return Keep;
        }
        let kb = self.known(b);
        if matches!(cc, IntCC::Eq | IntCC::Ne) {
            // A bit known to differ.
            return if (ka.zero & kb.one) | (ka.one & kb.zero) != 0 {
                Self::boolean(cc == IntCC::Ne)
            } else {
                Keep
            };
        }
        let sign = 1u64 << (w - 1);
        let (mut a_range, mut b_range) = ((ka.min(), ka.max()), (kb.min(), kb.max()));
        if is_signed(cc) {
            // With both sign bits known, flipping them turns the signed order into the unsigned.
            if (ka.zero | ka.one) & (kb.zero | kb.one) & sign == 0 {
                return Keep;
            }
            a_range = (a_range.0 ^ sign, a_range.1 ^ sign);
            b_range = (b_range.0 ^ sign, b_range.1 ^ sign);
        }
        let below = a_range.1 < b_range.0;
        let not_above = a_range.1 <= b_range.0;
        let above = a_range.0 > b_range.1;
        let not_below = a_range.0 >= b_range.1;
        let decided = match unsigned_of(cc) {
            IntCC::Ult if below => Some(true),
            IntCC::Ult if not_below => Some(false),
            IntCC::Ule if not_above => Some(true),
            IntCC::Ule if above => Some(false),
            IntCC::Ugt if above => Some(true),
            IntCC::Ugt if not_above => Some(false),
            IntCC::Uge if not_below => Some(true),
            IntCC::Uge if below => Some(false),
            _ => None,
        };
        decided.map_or(Keep, Self::boolean)
    }

    /// Comparisons of two 1-bit values are logic.
    fn bit_comparison(&mut self, inst: Inst, cc: IntCC, a: Inst, b: Inst) -> Rewrite {
        match (cc, self.konst(b)) {
            (IntCC::Ne, Some(0)) | (IntCC::Eq, Some(1)) => Rewrite::Value(a),
            (IntCC::Eq, Some(0)) | (IntCC::Ne, Some(1)) => Self::un(Op::Not, Ty::I1, a),
            (IntCC::Ne, None) => Self::bin(Op::Xor, Ty::I1, a, b),
            (IntCC::Eq, None) => {
                let differ = self.make(inst, InstData::binary(Op::Xor, Sub::NONE, Ty::I1, a, b, 0));
                Self::un(Op::Not, Ty::I1, differ)
            }
            _ => Keep,
        }
    }

    pub(super) fn select(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        let args = self.func.args(inst);
        let (cond, x, y) = (args[0], args[1], args[2]);
        if x == y {
            return Rewrite::Value(x);
        }
        if !data.lane().is_scalar() {
            return Keep;
        }
        let ty = data.ty;
        match self.konst(cond) {
            Some(0) => return Rewrite::Value(y),
            Some(_) => return Rewrite::Value(x),
            None => {}
        }
        if let Some(inverse) = self.unary(cond, Op::Not) {
            return Rewrite::Data(InstData::ternary(Op::Select, Sub::NONE, ty, inverse, y, x));
        }
        match (self.konst(x), self.konst(y)) {
            // The condition as a number.
            (Some(1), Some(0)) if ty == Ty::I1 => Rewrite::Value(cond),
            (Some(1), Some(0)) => Self::un(Op::ZExt, ty, cond),
            (Some(0), Some(1)) => {
                let inverse = self.make(inst, InstData::unary(Op::Not, Sub::NONE, Ty::I1, cond, 0));
                if ty == Ty::I1 { Rewrite::Value(inverse) } else { Self::un(Op::ZExt, ty, inverse) }
            }
            (_, Some(0)) if ty == Ty::I1 => Self::bin(Op::And, ty, cond, x),
            (Some(1), _) if ty == Ty::I1 => Self::bin(Op::Or, ty, cond, y),
            _ => Keep,
        }
    }

    // ---- flag formulas ----

    /// A 1-bit expression built from comparisons of one operand pair with `and or xor not`,
    /// 1-bit `eq`/`ne` and `select`: replaced by the single predicate (or constant) with the
    /// same truth table over the outcomes of the pair.
    pub(super) fn condition(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        let combinator = match data.op {
            Op::And | Op::Or | Op::Xor | Op::Not | Op::Select => true,
            Op::ICmp => self.bits(self.func.args(inst)[0]) == 1,
            _ => false,
        };
        if !combinator {
            return Keep;
        }
        // The pair comes from a leaf; a sign test of a difference names two candidate pairs.
        let mut candidates = [None; 4];
        let mut budget = CONDITION_BUDGET;
        self.candidate_subjects(inst, &mut candidates, &mut budget, true);
        for subject in candidates.into_iter().flatten() {
            let mut budget = CONDITION_BUDGET;
            let Some(table) = self.truth_table(inst, &subject, &mut budget, true) else { continue };
            let (all, possible) = match (subject.float, subject.b) {
                (true, _) => (FLOAT_ALL, FLOAT_ALL),
                (false, Rhs::Const(0)) => (INT_ALL, INT_ZERO_RHS),
                (false, _) => (INT_ALL, INT_ALL),
            };
            let table = table & all;
            if table & possible == 0 {
                return Self::boolean(false);
            }
            if table & possible == possible {
                return Self::boolean(true);
            }
            let found = if subject.float {
                FloatCC::ALL.iter().find(|&&cc| float_table(cc) == table).map(|&cc| cc as u8)
            } else {
                INT_ORDER.iter().find(|&&cc| (int_table(cc) ^ table) & possible == 0).map(|&cc| cc as u8)
            };
            let Some(kind) = found else { continue };
            let b = match subject.b {
                Rhs::Value(b) => b,
                Rhs::Const(value) => self.make_const(inst, self.func.ty(subject.a), value),
            };
            let op = if subject.float { Op::FCmp } else { Op::ICmp };
            return Rewrite::Data(InstData::binary(op, Sub::kind_only(kind), Ty::I1, subject.a, b, 0));
        }
        Keep
    }

    fn rhs(&self, value: Inst) -> Rhs {
        match self.konst(value) {
            Some(constant) if self.bits(value) <= 64 => Rhs::Const(constant),
            _ => Rhs::Value(value),
        }
    }

    fn same_operand(&self, value: Inst, rhs: Rhs) -> bool {
        self.rhs(value) == rhs
    }

    /// `(p, q)` when `value` is the wrapped difference `p - q` (also spelled `p + (-q)` for a
    /// constant `q`).
    fn difference(&self, value: Inst) -> Option<(Inst, Rhs)> {
        if let Some((p, q)) = self.binary(value, Op::Sub) {
            return Some((p, self.rhs(q)));
        }
        let (p, k) = self.binary_const(value, Op::Add)?;
        let w = self.bits(value);
        (w <= 64).then(|| (p, Rhs::Const(k.wrapping_neg() & mask(w))))
    }

    /// Collects the operand pairs the leaves of the condition `value` could be about.
    fn candidate_subjects(&self, value: Inst, out: &mut [Option<Subject>; 4], budget: &mut u32, root: bool) {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let mut add = |subject: Subject| {
            if let Some(slot) = out.iter_mut().find(|slot| slot.is_none() || **slot == Some(subject)) {
                *slot = Some(subject);
            }
        };
        let data = *self.func.inst(value);
        if !data.lane().is_scalar() {
            return;
        }
        let args = self.func.args(value);
        match data.op {
            Op::And | Op::Or | Op::Xor | Op::Not | Op::Select if data.ty == Ty::I1 => {
                for &arg in args {
                    self.candidate_subjects(arg, out, budget, false);
                }
            }
            Op::ICmp if self.bits(args[0]) == 1 && matches!(data.int_cc(), IntCC::Eq | IntCC::Ne) => {
                for &arg in args {
                    self.candidate_subjects(arg, out, budget, false);
                }
            }
            Op::ICmp if !root => {
                let bits = self.bits(args[0]);
                let zero_test = self.is_zero(args[1])
                    && matches!(data.int_cc(), IntCC::Eq | IntCC::Ne | IntCC::Slt | IntCC::Sge);
                if zero_test && let Some((p, q)) = self.difference(args[0]) {
                    add(Subject { float: false, a: p, b: q, bits });
                }
                add(Subject { float: false, a: args[0], b: self.rhs(args[1]), bits });
            }
            Op::SubBorrow | Op::SubOverflow if !root => {
                add(Subject { float: false, a: args[0], b: self.rhs(args[1]), bits: self.bits(args[0]) });
            }
            Op::FCmp if !root => {
                add(Subject { float: true, a: args[0], b: Rhs::Value(args[1]), bits: self.bits(args[0]) });
            }
            _ => {}
        }
    }

    /// The truth table of the condition `value` over the outcomes of `subject`, or `None` when
    /// some part of it is not a function of those outcomes.
    fn truth_table(&self, value: Inst, subject: &Subject, budget: &mut u32, root: bool) -> Option<u16> {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let all = if subject.float { FLOAT_ALL } else { INT_ALL };
        let data = *self.func.inst(value);
        if !data.lane().is_scalar() || data.ty != Ty::I1 {
            return None;
        }
        let args = self.func.args(value);
        let sub = |i: usize, budget: &mut u32| self.truth_table(args[i], subject, budget, false);
        Some(match data.op {
            Op::Const => {
                if data.imm() & 1 != 0 {
                    all
                } else {
                    0
                }
            }
            Op::And => sub(0, budget)? & sub(1, budget)?,
            Op::Or => sub(0, budget)? | sub(1, budget)?,
            Op::Xor => sub(0, budget)? ^ sub(1, budget)?,
            Op::Not => !sub(0, budget)? & all,
            Op::Select => {
                let cond = sub(0, budget)?;
                (cond & sub(1, budget)?) | (!cond & sub(2, budget)?)
            }
            Op::ICmp if self.bits(args[0]) == 1 && matches!(data.int_cc(), IntCC::Eq | IntCC::Ne) => {
                let differ = sub(0, budget)? ^ sub(1, budget)?;
                if data.int_cc() == IntCC::Ne { differ } else { !differ & all }
            }
            _ if root => return None,
            Op::ICmp if !subject.float && self.bits(args[0]) == subject.bits => {
                let cc = data.int_cc();
                if args[0] == subject.a && self.same_operand(args[1], subject.b) {
                    int_table(cc)
                } else if self.rhs(args[0]) == subject.b && args[1] == subject.a {
                    int_table(cc.swapped())
                } else if self.is_zero(args[1]) && self.difference(args[0]) == Some((subject.a, subject.b)) {
                    // A test of the wrapped difference against zero.
                    match cc {
                        IntCC::Eq => Z,
                        IntCC::Ne => all & !Z,
                        IntCC::Slt => N,
                        IntCC::Sge => all & !N,
                        _ => return None,
                    }
                } else {
                    return None;
                }
            }
            Op::SubBorrow | Op::SubOverflow if !subject.float && self.bits(args[0]) == subject.bits => {
                let carry_in = self.konst(args[2])?;
                let direct = args[0] == subject.a && self.same_operand(args[1], subject.b);
                let swapped = self.rhs(args[0]) == subject.b && args[1] == subject.a;
                match (data.op, carry_in, direct, swapped) {
                    // Overflow of a - b: the sign of the difference disagrees with a <s b.
                    (Op::SubOverflow, 0, true, _) => N ^ S,
                    (Op::SubBorrow, 0, true, _) => C,
                    (Op::SubBorrow, _, true, _) => C | Z,
                    (Op::SubBorrow, 0, _, true) => all & !(C | Z),
                    (Op::SubBorrow, _, _, true) => all & !C,
                    _ => return None,
                }
            }
            Op::FCmp if subject.float => {
                let table = float_table(data.float_cc());
                if args[0] == subject.a && subject.b == Rhs::Value(args[1]) {
                    table
                } else if args[1] == subject.a && subject.b == Rhs::Value(args[0]) {
                    float_swapped(table)
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }
}
