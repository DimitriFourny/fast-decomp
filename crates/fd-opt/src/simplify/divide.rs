//! Division and remainder.
//!
//! Three groups of rules:
//!
//! - identities and narrowing of the division operations themselves (the double-width division
//!   an x86 `div`/`idiv` lifts to, when the high half of the dividend is the extension of the
//!   low half);
//! - trap reasoning: when a division cannot trap, or traps exactly when a later one does;
//! - recovery of division by a constant from the multiply-high sequences compilers emit
//!   ([`Simplifier::division_idiom`]). A sequence is replaced only when the multiplier and shift
//!   are proven, by exact integer arithmetic, to compute the quotient for every input.

use fd_ir::{Inst, InstData, Op, Sub, Ty};

use super::known::mask;
use super::{Keep, Rewrite, Simplifier};

/// How far a rule looks along a block for a related instruction.
const SCAN: usize = 32;

fn sign_extend(value: u64, bits: u32) -> i128 {
    i128::from(((value << (64 - bits)) as i64) >> (64 - bits))
}

/// The divisor `d >= 2` with `floor(x * m / 2^s) == floor(x / d)` for every `x` in `0..=max`,
/// if there is one. `m >= 1`.
///
/// With `d = ceil(2^s / m)` and `e = m * d - 2^s >= 0`, write `x = q * d + r`, `0 <= r < d`.
/// Then `x * m = q * 2^s + (q * e + r * m)`, so the floors agree exactly when
/// `q * e + r * m < 2^s`. The left side grows with `q` and with `r`, so it is enough to check
/// the largest `x` (`q = max / d`, `r = max % d`) and the largest `x` with `r = d - 1`
/// (`q = max / d - 1`, when there is one).
fn unsigned_divisor(m: u128, s: u32, max: u128) -> Option<u128> {
    let (d, e) = candidate_divisor(m, s)?;
    floors_agree(m, s, d, e, max, false).then_some(d)
}

/// `d = ceil(2^s / m)` and `e = m * d - 2^s`, when `d >= 2`.
fn candidate_divisor(m: u128, s: u32) -> Option<(u128, u128)> {
    if m == 0 || s >= 126 {
        return None;
    }
    let power = 1u128 << s;
    let d = power.div_ceil(m);
    let e = m.checked_mul(d)?.checked_sub(power)?;
    (d >= 2).then_some((d, e))
}

/// Whether `q * e + r * m < 2^s` (`<= 2^s` when `inclusive`) for every `x = q * d + r` in
/// `1..=max`.
fn floors_agree(m: u128, s: u32, d: u128, e: u128, max: u128, inclusive: bool) -> bool {
    let power = 1u128 << s;
    let within = |q: u128, r: u128| {
        let Some(total) = q.checked_mul(e).and_then(|qe| r.checked_mul(m).and_then(|rm| qe.checked_add(rm)))
        else {
            return false;
        };
        if inclusive { total <= power } else { total < power }
    };
    let (q, r) = (max / d, max % d);
    within(q, r) && (q == 0 || within(q - 1, d - 1))
}

/// The divisor `d >= 2` with `floor(x * m / 2^s) + [x < 0] == trunc(x / d)` for every signed
/// `bits`-bit `x`, if there is one. `m >= 1`.
///
/// For `x >= 0` this is the unsigned condition on `0..2^(bits-1)`. For `x < 0`, with `y = -x`
/// in `1..=2^(bits-1)` and `y = q * d + r`: `floor(-y * m / 2^s) = -ceil(y * m / 2^s)` and
/// `y * m / 2^s = q + (q * e + r * m) / 2^s`, so the result is `-(q + 1) + 1 = -q` exactly when
/// `0 < q * e + r * m <= 2^s`. The lower bound holds for every `y >= 1` as soon as `e > 0`.
fn signed_divisor(m: u128, s: u32, bits: u32) -> Option<u128> {
    let (d, e) = candidate_divisor(m, s)?;
    let half = 1u128 << (bits - 1);
    let valid = e > 0
        && d < half
        && floors_agree(m, s, d, e, half - 1, false)
        && floors_agree(m, s, d, e, half, true);
    valid.then_some(d)
}

/// A value known to equal `floor(X * m / 2^shift)` in its low `valid` bits, where `X` is the
/// `x_bits`-bit value `x` read as signed or unsigned.
#[derive(Clone, Copy, Debug)]
struct Scaled {
    x: Inst,
    x_bits: u32,
    signed: bool,
    /// The multiplier, positive.
    m: u128,
    shift: u32,
    /// How many low bits of the value are the low bits of the exact result.
    valid: u32,
    /// What the bits above `valid` hold (when `valid` is less than the value's width).
    above: Above,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Above {
    Zeros,
    /// Copies of bit `valid - 1`.
    Sign,
}

impl Scaled {
    /// The range of the exact result over every `x`: it is monotonic in `x` since `m > 0`.
    /// `None` when it does not fit the arithmetic used here (then nothing is concluded).
    fn range(&self) -> Option<(i128, i128)> {
        if self.signed {
            let m = i128::try_from(self.m).ok()?;
            let half = 1i128 << (self.x_bits - 1);
            let scale = |x: i128| x.checked_mul(m).map(|product| product >> self.shift);
            return Some((scale(-half)?, scale(half - 1)?));
        }
        let max = (1u128 << self.x_bits) - 1;
        let high = match max.checked_mul(self.m) {
            Some(product) => product >> self.shift,
            None if self.shift >= 64 => {
                // max * m = (max * mh) * 2^64 + max * ml: drop 64 bits before the product can
                // overflow. floor((A * 2^64 + B) / 2^s) = floor((A + floor(B / 2^64)) / 2^(s - 64)).
                let (mh, ml) = (self.m >> 64, self.m & u128::from(u64::MAX));
                let upper = max.checked_mul(mh)?.checked_add((max * ml) >> 64)?;
                upper >> (self.shift - 64)
            }
            None => return None,
        };
        Some((0, i128::try_from(high).ok()?))
    }

    /// Whether a `width`-bit value described by `self` holds the exact result as a signed
    /// number.
    fn exact_signed(&self, width: u32) -> bool {
        let Some((low, high)) = self.range() else { return false };
        let fits = |bits: u32| low >= -(1i128 << (bits - 1)) && high < (1i128 << (bits - 1));
        if self.valid >= width {
            fits(width)
        } else {
            match self.above {
                Above::Sign => fits(self.valid),
                // Zeros above: a non-negative result that leaves the top valid bit clear.
                Above::Zeros => low >= 0 && high < (1i128 << self.valid),
            }
        }
    }

    /// Whether a `width`-bit value described by `self` holds the exact result as an unsigned
    /// number.
    fn exact_unsigned(&self, width: u32) -> bool {
        let Some((low, high)) = self.range() else { return false };
        let bits = self.valid.min(width);
        let in_range = low >= 0 && high < (1i128 << bits);
        match self.above {
            _ if self.valid >= width => in_range,
            Above::Zeros => in_range,
            Above::Sign => low >= 0 && high < (1i128 << (bits - 1)),
        }
    }
}

impl Simplifier<'_> {
    pub(super) fn division(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        let (op, ty) = (data.op, data.ty);
        let w = ty.bits();
        let args = self.func.args(inst);
        let (a, b) = (args[0], args[1]);
        let quotient = matches!(op, Op::UDiv | Op::SDiv);
        let unsigned = matches!(op, Op::UDiv | Op::URem);
        if let Some(c) = self.konst(b) {
            if c == 1 {
                return if quotient { Rewrite::Value(a) } else { self.zero_of(ty) };
            }
            if unsigned && w <= 64 && c.is_power_of_two() {
                return if quotient {
                    let count = self.make_count(inst, w, c.trailing_zeros());
                    Self::bin(Op::LShr, ty, a, count)
                } else {
                    let low = self.make_const(inst, ty, c - 1);
                    Self::bin(Op::And, ty, a, low)
                };
            }
            // (x / c1) / c
            if op == Op::UDiv
                && w <= 64
                && c != 0
                && let Some((x, c1)) = self.binary_const(a, Op::UDiv)
                && c1 != 0
            {
                return match c1.checked_mul(c).filter(|&product| product <= mask(w)) {
                    Some(product) => {
                        let divisor = self.make_const(inst, ty, product);
                        Self::bin(Op::UDiv, ty, x, divisor)
                    }
                    None => self.zero_of(ty),
                };
            }
        }
        self.narrow_division(inst, op, ty, a, b)
    }

    /// A division of extended operands done at the width they were extended from.
    ///
    /// Unsigned: `zext(x) / zext(y)` is `zext(x / y)`, and traps for the same inputs (`y = 0`).
    /// Signed: `sext(x) / sext(y)` is `sext(x / y)` except for `MIN / -1`, where the wide
    /// division yields `2^(n-1)` and the narrow one traps. So the signed form needs that case
    /// excluded: by the known bits of the operands, or by a narrow division of the same operands
    /// that executes earlier in the block (had it trapped, this instruction would not run).
    fn narrow_division(&mut self, inst: Inst, op: Op, ty: Ty, a: Inst, b: Inst) -> Rewrite {
        let unsigned = matches!(op, Op::UDiv | Op::URem);
        let extension = if unsigned { Op::ZExt } else { Op::SExt };
        let Some(x) = self.unary(a, extension) else { return Keep };
        let narrow = self.func.ty(x);
        let n = narrow.bits();
        if n > 64 {
            return Keep;
        }
        // A signed division by a zero-extended value of fewer bits: the divisor is not negative,
        // so it is also the sign extension of its zero extension to the narrow width, and it
        // is not -1 (`idiv r64` by a register written as 32 bits).
        if !unsigned
            && let Some(y) = self.unary(b, Op::ZExt)
            && self.bits(y) < n
        {
            let y = self.make(inst, InstData::unary(Op::ZExt, Sub::NONE, narrow, y, 0));
            let result = self.make(inst, InstData::binary(op, Sub::NONE, narrow, x, y, 0));
            return Self::un(extension, ty, result);
        }
        // The divisor at the narrow width: the same extension (possibly from fewer bits still,
        // `idiv r64` after `movsxd`), or a constant in range.
        let y = if let Some(y) = self.unary(b, extension) {
            if self.bits(y) > n {
                return Keep;
            }
            Some(y)
        } else {
            None
        };
        let constant = match (y, self.konst(b)) {
            (Some(_), _) => None,
            (None, Some(c)) => {
                // The constant must be a value the extension can produce. A constant of more
                // than 64 bits that `konst` returns is non-negative.
                let c_narrow = c & mask(n);
                let wide =
                    if ty.bits() <= 64 && !unsigned { sign_extend(c, ty.bits()) } else { i128::from(c) };
                let narrow = if unsigned { i128::from(c_narrow) } else { sign_extend(c_narrow, n) };
                if wide != narrow || c == 0 {
                    return Keep;
                }
                Some(c_narrow)
            }
            _ => return Keep,
        };
        if !unsigned {
            let safe = match constant {
                Some(c) => c != mask(n),
                None => {
                    let y = y.unwrap_or(b);
                    self.not_min_over_minus_one(x, y) || self.narrow_division_precedes(inst, x, y)
                }
            };
            if !safe {
                return Keep;
            }
        }
        let y = match (y, constant) {
            (Some(y), _) if self.func.ty(y) == narrow => y,
            (Some(y), _) => self.make(inst, InstData::unary(extension, Sub::NONE, narrow, y, 0)),
            (None, Some(c)) => self.make_const(inst, narrow, c),
            (None, None) => return Keep,
        };
        let result = self.make(inst, InstData::binary(op, Sub::NONE, narrow, x, y, 0));
        Self::un(extension, ty, result)
    }

    /// Whether known bits exclude `x == MIN` or `y == -1`, for `y` of the width of `x` or
    /// sign-extended to it from fewer bits (it is -1 exactly when the narrow value is).
    fn not_min_over_minus_one(&mut self, x: Inst, y: Inst) -> bool {
        let (n, m) = (self.bits(x), self.bits(y));
        if n > 64 || m > n {
            return false;
        }
        let (kx, ky) = (self.known(x), self.known(y));
        let min = 1u64 << (n - 1);
        // MIN has only the top bit set; -1 has every bit set.
        kx.zero & min != 0 || kx.one & (mask(n) & !min) != 0 || ky.zero & mask(m) != 0
    }

    /// Whether a signed division or remainder of exactly `x` by `y` (or by the sign extension
    /// of `y` to the width of `x`) comes earlier in the block of `inst`.
    fn narrow_division_precedes(&self, inst: Inst, x: Inst, y: Inst) -> bool {
        let mut cursor = self.func.prev_inst(inst);
        for _ in 0..SCAN {
            let Some(earlier) = cursor else { return false };
            if matches!(self.op(earlier), Op::SDiv | Op::SRem) {
                let args = self.func.args(earlier);
                if args[0] == x && (args[1] == y || self.unary(args[1], Op::SExt) == Some(y)) {
                    return true;
                }
            }
            cursor = self.func.prev_inst(earlier);
        }
        false
    }

    /// Whether the division `inst` yields a value for every input.
    pub(super) fn division_cannot_trap(&mut self, inst: Inst) -> bool {
        let args = self.func.args(inst);
        let (a, b) = (args[0], args[1]);
        let n = self.bits(b);
        if n > 64 {
            return false;
        }
        let divisor = self.known(b);
        if divisor.one == 0 {
            return false; // may be zero
        }
        matches!(self.op(inst), Op::UDiv | Op::URem) || self.not_min_over_minus_one(a, b)
    }

    /// Whether the unused division `inst` traps only when a division of the same operands and
    /// signedness (so with the same trapping inputs) traps as well: one earlier in the block, or
    /// one later in the block with nothing observable in between.
    pub(super) fn trap_is_repeated(&self, inst: Inst) -> bool {
        let unsigned = matches!(self.op(inst), Op::UDiv | Op::URem);
        let args = [self.func.args(inst)[0], self.func.args(inst)[1]];
        let same_trap = |other: Inst| {
            let op = self.op(other);
            let same_kind =
                if unsigned { matches!(op, Op::UDiv | Op::URem) } else { matches!(op, Op::SDiv | Op::SRem) };
            same_kind && self.func.args(other) == args
        };
        let mut cursor = self.func.prev_inst(inst);
        for _ in 0..SCAN {
            let Some(earlier) = cursor else { break };
            if same_trap(earlier) {
                return true;
            }
            cursor = self.func.prev_inst(earlier);
        }
        let mut cursor = self.func.next_inst(inst);
        for _ in 0..SCAN {
            let Some(later) = cursor else { return false };
            if same_trap(later) {
                return true;
            }
            if !self.is_unobservable(later) {
                return false;
            }
            cursor = self.func.next_inst(later);
        }
        false
    }

    /// An instruction that can neither trap nor be observed: a trap may move across it.
    pub(super) fn is_unobservable(&self, inst: Inst) -> bool {
        let op = self.op(inst);
        (op.is_pure() && !op.may_trap()) || matches!(op, Op::Param | Op::Load) || op.is_projection()
    }

    /// `x - (x / c) * c` is `x % c` (a division by a non-zero constant does not trap).
    pub(super) fn remainder_from_quotient(&mut self, data: &InstData, x: Inst, product: Inst) -> Rewrite {
        let ty = data.ty;
        let w = ty.bits();
        if w > 64 {
            return Keep;
        }
        let (quotient, factor) = if let Some((q, c)) = self.binary_const(product, Op::Mul) {
            (q, c)
        } else if let Some((q, k)) = self.binary_const(product, Op::Shl) {
            if k >= u64::from(w) {
                return Keep;
            }
            (q, 1u64 << k)
        } else {
            return Keep;
        };
        for (div, rem) in [(Op::UDiv, Op::URem), (Op::SDiv, Op::SRem)] {
            if let Some((dividend, divisor)) = self.binary(quotient, div)
                && dividend == x
                && let Some(c) = self.konst(divisor)
                && c == factor & mask(w)
                && c != 0
                && (div == Op::UDiv || c != mask(w))
            {
                return Self::bin(rem, ty, x, divisor);
            }
        }
        Keep
    }

    // ---- division by a constant from a multiply-high sequence ----

    /// Recognises the end of a sequence computing `x / d` or `x % d` for a constant `d`.
    pub(super) fn division_idiom(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        if !data.lane().is_scalar() || data.ty.bits() > 64 {
            return Keep;
        }
        let args = self.func.args(inst);
        match data.op {
            Op::Add | Op::Sub => {
                let (a, b) = (args[0], args[1]);
                if let Some(rewrite) = self.signed_quotient(inst, data, a, b) {
                    return rewrite;
                }
                if data.op == Op::Add {
                    // x + q * (-d)
                    for (x, product) in [(a, b), (b, a)] {
                        if let Some(rewrite) = self.remainder_from_negated_product(data, x, product) {
                            return rewrite;
                        }
                    }
                }
                if data.op == Op::Sub
                    && let Some(rewrite) = self.signed_power_of_two_remainder(inst, data, a, b)
                {
                    return rewrite;
                }
                self.unsigned_quotient(inst, data)
            }
            Op::AShr => match self.signed_power_of_two_quotient(inst, data, args[0], args[1]) {
                Some(rewrite) => rewrite,
                None => self.unsigned_quotient(inst, data),
            },
            _ => self.unsigned_quotient(inst, data),
        }
    }

    /// Whether `value` is the rounding bias of a signed division of `x` by `2^k`: `2^k - 1`
    /// when `x` is negative and 0 otherwise, spelled `(x >>s w-1) >>u (w-k)`,
    /// `(x >>s w-1) & (2^k - 1)` or, for `k = 1`, `x >>u w-1`.
    fn is_sign_bias(&self, value: Inst, x: Inst, k: u32) -> bool {
        let w = self.bits(x);
        let sign_mask = |v: Inst| self.binary_const(v, Op::AShr) == Some((x, u64::from(w) - 1));
        if let Some((inner, count)) = self.binary_const(value, Op::LShr) {
            return (count == u64::from(w - k) && sign_mask(inner))
                || (k == 1 && inner == x && count == u64::from(w) - 1);
        }
        matches!(self.binary_const(value, Op::And), Some((inner, low)) if low == mask(k) && sign_mask(inner))
    }

    /// `x + bias` for the bias of a signed division by `2^k`, in one of its spellings, including
    /// `x <s 0 ? x + (2^k - 1) : x`.
    fn is_biased(&self, value: Inst, x: Inst, k: u32) -> bool {
        if let Some((a, b)) = self.binary(value, Op::Add) {
            return (a == x && self.is_sign_bias(b, x, k)) || (b == x && self.is_sign_bias(a, x, k));
        }
        if !self.is(value, Op::Select) {
            return false;
        }
        let args = self.func.args(value);
        let (cond, if_true, if_false) = (args[0], args[1], args[2]);
        let w = self.bits(x);
        let plus_bias = |v: Inst| self.binary_const(v, Op::Add) == Some((x, mask(k)));
        let Some((left, right)) = self.binary(cond, Op::ICmp) else { return false };
        if left != x {
            return false;
        }
        match (self.func.inst(cond).int_cc(), self.konst(right)) {
            // x <s 0
            (fd_ir::IntCC::Slt, Some(0)) => plus_bias(if_true) && if_false == x,
            // x >s -1
            (fd_ir::IntCC::Sgt, Some(c)) if c == mask(w) => if_true == x && plus_bias(if_false),
            _ => false,
        }
    }

    /// The quotient of a signed division by `2^k`: `(x + bias) >>s k`. The bias makes the
    /// arithmetic shift round toward zero; it cannot overflow, since it is added to negative
    /// values only.
    fn signed_power_of_two_quotient(
        &mut self,
        inst: Inst,
        data: &InstData,
        biased: Inst,
        count: Inst,
    ) -> Option<Rewrite> {
        let w = data.ty.bits();
        let k = u32::try_from(self.konst(count)?).ok()?;
        if k == 0 || k + 2 > w {
            return None;
        }
        let x = self.biased_operand(biased)?;
        if !self.is_biased(biased, x, k) {
            return None;
        }
        let divisor = self.make_const(inst, data.ty, 1 << k);
        Some(Self::bin(Op::SDiv, data.ty, x, divisor))
    }

    /// The `x` a biased value `x + bias` could be about.
    fn biased_operand(&self, biased: Inst) -> Option<Inst> {
        if let Some((a, b)) = self.binary(biased, Op::Add) {
            // The operand that is not a shift or mask of the other.
            let from = |v: Inst| matches!(self.op(v), Op::LShr | Op::And);
            return if from(b) {
                Some(a)
            } else if from(a) {
                Some(b)
            } else {
                None
            };
        }
        let cond = self.is(biased, Op::Select).then(|| self.func.args(biased)[0])?;
        self.binary(cond, Op::ICmp).map(|(x, _)| x)
    }

    /// The remainder of a signed division by `2^k`: `((x + bias) & (2^k - 1)) - bias`, or
    /// `x - ((x + bias) & -2^k)`.
    fn signed_power_of_two_remainder(
        &mut self,
        inst: Inst,
        data: &InstData,
        a: Inst,
        b: Inst,
    ) -> Option<Rewrite> {
        let w = data.ty.bits();
        let m = mask(w);
        let (x, k) = if let Some((biased, low)) = self.binary_const(a, Op::And) {
            // ((x + bias) & (2^k - 1)) - bias, with the very same bias value.
            let k = (low.wrapping_add(1)).trailing_zeros();
            if low != mask(k) {
                return None;
            }
            let (p, q) = self.binary(biased, Op::Add)?;
            let x = if p == b {
                q
            } else if q == b {
                p
            } else {
                return None;
            };
            if k == 0 || k + 2 > w || !self.is_sign_bias(b, x, k) {
                return None;
            }
            (x, k)
        } else {
            // x - ((x + bias) & -2^k)
            let (biased, high) = self.binary_const(b, Op::And)?;
            let k = high.trailing_zeros();
            if k == 0 || k + 2 > w || high != m & !mask(k) || !self.is_biased(biased, a, k) {
                return None;
            }
            (a, k)
        };
        let divisor = self.make_const(inst, data.ty, 1 << k);
        Some(Self::bin(Op::SRem, data.ty, x, divisor))
    }

    /// `x + (x / c) * (-c)`.
    fn remainder_from_negated_product(&mut self, data: &InstData, x: Inst, product: Inst) -> Option<Rewrite> {
        let w = data.ty.bits();
        let (quotient, factor) = self.binary_const(product, Op::Mul)?;
        for (div, rem) in [(Op::UDiv, Op::URem), (Op::SDiv, Op::SRem)] {
            if let Some((dividend, divisor)) = self.binary(quotient, div)
                && dividend == x
                && let Some(c) = self.konst(divisor)
                && c != 0
                && c.wrapping_neg() & mask(w) == factor
                && (div == Op::UDiv || c != mask(w))
            {
                return Some(Self::bin(rem, data.ty, x, divisor));
            }
        }
        None
    }

    /// `inst` as `floor(x * m / 2^s)` with an unsigned `x`, and that being `x / d`.
    fn unsigned_quotient(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        // Only the last step of a sequence can be a quotient: a shift, a slice, or the add of
        // the add-back form.
        let Some(scaled) = self.scaled(inst, 0) else { return Keep };
        let w = data.ty.bits();
        if scaled.signed || scaled.shift == 0 || !scaled.exact_unsigned(w) {
            return Keep;
        }
        let max = (1u128 << scaled.x_bits) - 1;
        let Some(d) = unsigned_divisor(scaled.m, scaled.shift, max) else { return Keep };
        let Ok(d) = u64::try_from(d) else { return Keep };
        if u128::from(d) > max || d.is_power_of_two() {
            return Keep;
        }
        let x_ty = self.func.ty(scaled.x);
        let divisor = self.make_const(inst, x_ty, d);
        self.resized(inst, data.ty, Op::UDiv, scaled.x, divisor, Op::ZExt)
    }

    /// `op(x, divisor)` computed at the width of `x`, as a rewrite of `inst` of type `ty`.
    fn resized(&mut self, inst: Inst, ty: Ty, op: Op, x: Inst, divisor: Inst, extension: Op) -> Rewrite {
        let x_ty = self.func.ty(x);
        if x_ty == ty {
            return Self::bin(op, ty, x, divisor);
        }
        let narrow = self.make(inst, InstData::binary(op, Sub::NONE, x_ty, x, divisor, 0));
        if x_ty.bits() < ty.bits() {
            Self::un(extension, ty, narrow)
        } else {
            Self::un(Op::Trunc, ty, narrow)
        }
    }

    /// The signed quotient: `floor(x * m / 2^s)` plus one when `x` is negative, spelled
    /// `t - (z >>s w-1)` or `t + (z >>u w-1)` where `z` has the sign of `x`; or the negated
    /// quotient `(z >>s w-1) - t`.
    fn signed_quotient(&mut self, inst: Inst, data: &InstData, a: Inst, b: Inst) -> Option<Rewrite> {
        let w = data.ty.bits();
        // t - (z >>s w-1), (z >>s w-1) - t (the negated quotient), t + (z >>u w-1).
        let candidates: &[(Inst, Inst, Op, bool)] = match data.op {
            Op::Sub => &[(a, b, Op::AShr, false), (b, a, Op::AShr, true)],
            _ => &[(a, b, Op::LShr, false), (b, a, Op::LShr, false)],
        };
        for &(t, sign, shift, negated) in candidates {
            let Some((z, count)) = self.binary_const(sign, shift) else { continue };
            if count != u64::from(w) - 1 || self.bits(z) != w {
                continue;
            }
            let Some(scaled) = self.scaled(t, 0) else { continue };
            if !scaled.signed || scaled.shift == 0 || !scaled.exact_signed(w) {
                continue;
            }
            // `z` is negative exactly when `x` is: `x` itself (extended), or an exact
            // `floor(x * m' / 2^s')` with `m' > 0`.
            let sign_of_x = z == scaled.x
                || self.unary(z, Op::SExt) == Some(scaled.x)
                || self
                    .scaled(z, 0)
                    .is_some_and(|other| other.signed && other.x == scaled.x && other.exact_signed(w));
            if !sign_of_x {
                continue;
            }
            let d = signed_divisor(scaled.m, scaled.shift, scaled.x_bits)?;
            let d = u64::try_from(d).ok()?;
            if d.is_power_of_two() {
                return None;
            }
            let x_ty = self.func.ty(scaled.x);
            let d = if negated { d.wrapping_neg() & mask(scaled.x_bits) } else { d };
            let divisor = self.make_const(inst, x_ty, d);
            return Some(self.resized(inst, data.ty, Op::SDiv, scaled.x, divisor, Op::SExt));
        }
        None
    }

    /// Describes `value` as a scaled multiple of some `x`, following the operations compilers
    /// use between the multiplication and the quotient.
    fn scaled(&self, value: Inst, depth: u32) -> Option<Scaled> {
        if depth > 8 {
            return None;
        }
        let data = *self.func.inst(value);
        let w = data.ty.bits();
        if !data.lane().is_scalar() || w > 64 {
            return None;
        }
        let args = self.func.args(value);
        match data.op {
            Op::MulHiU | Op::MulHiS => {
                let m = self.konst(args[1])?;
                let signed = data.op == Op::MulHiS;
                let m = if signed { u128::try_from(sign_extend(m, w)).ok()? } else { u128::from(m) };
                (m != 0).then_some(Scaled {
                    x: args[0],
                    x_bits: w,
                    signed,
                    m,
                    shift: w,
                    valid: w,
                    above: Above::Zeros,
                })
            }
            Op::Mul => {
                // The product of an extended x and a constant small enough not to wrap.
                let m = self.konst(args[1])?;
                let (x, signed) = self.extended(args[0])?;
                let n = self.bits(x);
                let room = w.checked_sub(n)?;
                let m = if signed { u128::try_from(sign_extend(m, w)).ok()? } else { u128::from(m) };
                (m != 0 && m < (1u128 << room)).then_some(Scaled {
                    x,
                    x_bits: n,
                    signed,
                    m,
                    shift: 0,
                    valid: w,
                    above: Above::Zeros,
                })
            }
            Op::LShr | Op::AShr => {
                let count = u32::try_from(self.konst(args[1])?).ok()?;
                let inner = self.scaled(args[0], depth + 1)?;
                if inner.valid < w || count >= w {
                    return None;
                }
                let above = if data.op == Op::LShr { Above::Zeros } else { Above::Sign };
                Some(Scaled { shift: inner.shift + count, valid: w - count, above, ..inner })
            }
            Op::Trunc | Op::Extract => {
                let lo = if data.op == Op::Extract { data.aux() } else { 0 };
                let inner = self.scaled(args[0], depth + 1)?;
                let source = self.bits(args[0]);
                if source > 64 {
                    return None;
                }
                if lo == 0 {
                    // The low bits: validity above the new width is simply cut off.
                    return Some(Scaled { valid: inner.valid.min(w), ..inner });
                }
                // A slice from the middle must lie in the valid bits.
                (lo + w <= inner.valid).then_some(Scaled { shift: inner.shift + lo, valid: w, ..inner })
            }
            Op::Add => {
                for (t, other) in [(args[0], args[1]), (args[1], args[0])] {
                    // mulhis(x, c) + x for a negative c: floor(x * c / 2^w) + x is
                    // floor(x * (c + 2^w) / 2^w), and c + 2^w is c read as unsigned.
                    if let Some((x, c)) = self.binary_const(t, Op::MulHiS)
                        && x == other
                        && sign_extend(c, w) < 0
                    {
                        let sum = Scaled {
                            x,
                            x_bits: w,
                            signed: true,
                            m: u128::from(c),
                            shift: w,
                            valid: w,
                            above: Above::Zeros,
                        };
                        // The sum is computed in w bits; it is the exact value only if that fits.
                        return sum.exact_signed(w).then_some(sum);
                    }
                    // t + ((x - t) >> 1): the add-back form for a multiplier of one bit too many.
                    let Some(inner) = self.scaled(t, depth + 1) else { continue };
                    if !inner.signed
                        && inner.valid >= w
                        && inner.x_bits == w
                        && (1..=100).contains(&inner.shift)
                        && let Some((difference, 1)) = self.binary_const(other, Op::LShr)
                        && self.binary(difference, Op::Sub) == Some((inner.x, t))
                        && inner.exact_unsigned(w)
                        && inner.m < (1u128 << inner.shift)
                    {
                        // t <= x, so x - t does not wrap and t + (x - t) / 2 = floor((x + t) / 2).
                        return Some(Scaled {
                            m: inner.m + (1u128 << inner.shift),
                            shift: inner.shift + 1,
                            valid: w,
                            ..inner
                        });
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// `x` and whether it is sign-extended, when `value` is an extension of `x`.
    fn extended(&self, value: Inst) -> Option<(Inst, bool)> {
        if let Some(x) = self.unary(value, Op::ZExt) {
            return Some((x, false));
        }
        self.unary(value, Op::SExt).map(|x| (x, true))
    }
}
