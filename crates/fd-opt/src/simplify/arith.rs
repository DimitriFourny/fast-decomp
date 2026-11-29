//! Integer arithmetic, bitwise operations, shifts and rotates.
//!
//! Canonical forms (so that later rules and common-subexpression elimination see one spelling):
//! constants on the right (multiply-highs included: MSVC's `mov rax, M; imul rcx` puts the
//! multiplier first); `x - c` is `x + (-c)`; `x * 2^k` is `x << k`; `x ^ -1` is `not x`;
//! `x + x` is `x << 1`. Rules that compute a new constant apply to values of at most 64 bits.

use fd_ir::{Inst, InstData, Op, Ty};

use super::known::mask;
use super::{Keep, Rewrite, Simplifier};

impl Simplifier<'_> {
    pub(super) fn arithmetic(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        let args = self.func.args(inst);
        let scalar = data.lane().is_scalar();
        match data.op {
            Op::Neg | Op::Not => {
                let a = args[0];
                if scalar { self.negation(inst, data, a) } else { Keep }
            }
            _ => {
                let (a, b) = (args[0], args[1]);
                // Constants go right (`sub` is not commutative and has its own forms).
                if data.op != Op::Sub && self.is_const(a) && !self.is_const(b) {
                    return Rewrite::Data(InstData::binary(data.op, data.sub, data.ty, b, a, 0));
                }
                match data.op {
                    Op::Add => self.add(inst, data, a, b, scalar),
                    Op::Sub => self.sub(inst, data, a, b, scalar),
                    Op::Mul if scalar => self.mul(inst, data, a, b),
                    Op::And | Op::Or | Op::Xor => self.bitwise(inst, data, a, b),
                    _ => Keep,
                }
            }
        }
    }

    fn add(&mut self, inst: Inst, data: &InstData, a: Inst, b: Inst, scalar: bool) -> Rewrite {
        let ty = data.ty;
        if self.is_zero(b) {
            return Rewrite::Value(a);
        }
        if !scalar {
            return Keep;
        }
        // (-x) + y, x + (-y)
        if let Some(y) = self.unary(b, Op::Neg) {
            return Self::bin(Op::Sub, ty, a, y);
        }
        if let Some(x) = self.unary(a, Op::Neg) {
            return Self::bin(Op::Sub, ty, b, x);
        }
        // x + (y - x), (y - x) + x
        if let Some((y, x)) = self.binary(b, Op::Sub)
            && x == a
        {
            return Rewrite::Value(y);
        }
        if let Some((y, x)) = self.binary(a, Op::Sub)
            && x == b
        {
            return Rewrite::Value(y);
        }
        let w = ty.bits();
        if w > 64 {
            return Keep;
        }
        let m = mask(w);
        if let Some(c) = self.konst(b) {
            // (x + c1) + c
            if let Some((x, c1)) = self.binary_const(a, Op::Add) {
                let sum = self.make_const(inst, ty, c1.wrapping_add(c) & m);
                return Self::bin(Op::Add, ty, x, sum);
            }
            // (c1 - x) + c
            if let Some((left, x)) = self.binary(a, Op::Sub)
                && let Some(c1) = self.konst(left)
            {
                let sum = self.make_const(inst, ty, c1.wrapping_add(c) & m);
                return Self::bin(Op::Sub, ty, sum, x);
            }
            // (not x) + 1
            if c == 1
                && let Some(x) = self.unary(a, Op::Not)
            {
                return Self::un(Op::Neg, ty, x);
            }
            return Keep;
        }
        if a == b {
            let one = self.make_count(inst, w, 1);
            return Self::bin(Op::Shl, ty, a, one);
        }
        // x + x * c, x + (x << k): the forms `lea` produces.
        for (x, other) in [(a, b), (b, a)] {
            if let Some(factor) = self.multiple_of(other, x, w) {
                let factor = self.make_const(inst, ty, factor.wrapping_add(1) & m);
                return Self::bin(Op::Mul, ty, x, factor);
            }
        }
        Keep
    }

    /// When `value` is `x * c` or `x << k` for the given `x`: the factor.
    pub(super) fn multiple_of(&self, value: Inst, x: Inst, w: u32) -> Option<u64> {
        if let Some((y, c)) = self.binary_const(value, Op::Mul)
            && y == x
        {
            return Some(c);
        }
        if let Some((y, k)) = self.binary_const(value, Op::Shl)
            && y == x
            && k < u64::from(w)
        {
            return Some((1u64 << k) & mask(w));
        }
        None
    }

    fn sub(&mut self, inst: Inst, data: &InstData, a: Inst, b: Inst, scalar: bool) -> Rewrite {
        let ty = data.ty;
        if self.is_zero(b) {
            return Rewrite::Value(a);
        }
        if a == b {
            return self.zero_of(ty);
        }
        if !scalar {
            return Keep;
        }
        if self.is_zero(a) {
            return Self::un(Op::Neg, ty, b);
        }
        if let Some(y) = self.unary(b, Op::Neg) {
            return Self::bin(Op::Add, ty, a, y);
        }
        // (x + y) - x, (x + y) - y
        if let Some((x, y)) = self.binary(a, Op::Add) {
            if x == b {
                return Rewrite::Value(y);
            }
            if y == b {
                return Rewrite::Value(x);
            }
        }
        // x - (x + y), x - (y + x), x - (x - y)
        if let Some((x, y)) = self.binary(b, Op::Add) {
            if x == a {
                return Self::un(Op::Neg, ty, y);
            }
            if y == a {
                return Self::un(Op::Neg, ty, x);
            }
        }
        if let Some((x, y)) = self.binary(b, Op::Sub)
            && x == a
        {
            return Rewrite::Value(y);
        }
        let w = ty.bits();
        if w > 64 {
            return Keep;
        }
        let m = mask(w);
        if let Some(c) = self.konst(b) {
            let negated = self.make_const(inst, ty, c.wrapping_neg() & m);
            return Self::bin(Op::Add, ty, a, negated);
        }
        if let Some(c1) = self.konst(a) {
            // c1 - (x + c2)
            if let Some((x, c2)) = self.binary_const(b, Op::Add) {
                let difference = self.make_const(inst, ty, c1.wrapping_sub(c2) & m);
                return Self::bin(Op::Sub, ty, difference, x);
            }
            return Keep;
        }
        // x * c - x, (x << k) - x
        if let Some(factor) = self.multiple_of(a, b, w) {
            let factor = self.make_const(inst, ty, factor.wrapping_sub(1) & m);
            return Self::bin(Op::Mul, ty, b, factor);
        }
        self.remainder_from_quotient(data, a, b)
    }

    fn negation(&mut self, inst: Inst, data: &InstData, a: Inst) -> Rewrite {
        let ty = data.ty;
        let w = ty.bits();
        if data.op == Op::Neg {
            if let Some(x) = self.unary(a, Op::Neg) {
                return Rewrite::Value(x);
            }
            if let Some((x, y)) = self.binary(a, Op::Sub) {
                return Self::bin(Op::Sub, ty, y, x);
            }
            // -(zext b) for a 1-bit b is 0 or -1: the sign extension (`sbb eax, eax`).
            if let Some(bit) = self.unary(a, Op::ZExt)
                && self.func.ty(bit) == Ty::I1
            {
                return Self::un(Op::SExt, ty, bit);
            }
            if w <= 64
                && let Some((x, c)) = self.binary_const(a, Op::Mul)
            {
                let negated = self.make_const(inst, ty, c.wrapping_neg() & mask(w));
                return Self::bin(Op::Mul, ty, x, negated);
            }
            return Keep;
        }
        if let Some(x) = self.unary(a, Op::Not) {
            return Rewrite::Value(x);
        }
        // not (x + -1) is -x; not (-x) is x - 1.
        if let Some((x, c)) = self.binary(a, Op::Add)
            && self.is_ones(c)
        {
            return Self::un(Op::Neg, ty, x);
        }
        if w <= 64 {
            if let Some(x) = self.unary(a, Op::Neg) {
                let minus_one = self.make_const(inst, ty, mask(w));
                return Self::bin(Op::Add, ty, x, minus_one);
            }
            if let Some((x, c)) = self.binary_const(a, Op::Xor) {
                let flipped = self.make_const(inst, ty, !c & mask(w));
                return Self::bin(Op::Xor, ty, x, flipped);
            }
        }
        if ty == Ty::I1 {
            // The inverse predicate: one comparison instead of a comparison and a `not`.
            let inner = *self.func.inst(a);
            if inner.lane().is_scalar() {
                let args = self.func.args(a);
                match inner.op {
                    Op::ICmp => return Self::icmp(inner.int_cc().inverse(), args[0], args[1]),
                    Op::FCmp => return Self::fcmp(inner.float_cc().inverse(), args[0], args[1]),
                    _ => {}
                }
            }
        }
        Keep
    }

    fn mul(&mut self, inst: Inst, data: &InstData, a: Inst, b: Inst) -> Rewrite {
        let ty = data.ty;
        let w = ty.bits();
        let Some(c) = self.konst(b) else { return Keep };
        match c {
            0 => return self.zero_of(ty),
            1 => return Rewrite::Value(a),
            _ => {}
        }
        if w > 64 {
            return Keep;
        }
        let m = mask(w);
        if c == m {
            return Self::un(Op::Neg, ty, a);
        }
        if c.is_power_of_two() {
            let count = self.make_count(inst, w, c.trailing_zeros());
            return Self::bin(Op::Shl, ty, a, count);
        }
        // (x * c1) * c, (x << k) * c, (-x) * c
        if let Some((x, c1)) = self.binary_const(a, Op::Mul) {
            let product = self.make_const(inst, ty, c1.wrapping_mul(c) & m);
            return Self::bin(Op::Mul, ty, x, product);
        }
        if let Some((x, k)) = self.binary_const(a, Op::Shl)
            && k < u64::from(w)
        {
            let product = self.make_const(inst, ty, (c << k) & m);
            return Self::bin(Op::Mul, ty, x, product);
        }
        if let Some(x) = self.unary(a, Op::Neg) {
            let negated = self.make_const(inst, ty, c.wrapping_neg() & m);
            return Self::bin(Op::Mul, ty, x, negated);
        }
        Keep
    }

    /// `and`, `or`, `xor`: bitwise whatever the lane width, so the rules hold for vectors too.
    fn bitwise(&mut self, inst: Inst, data: &InstData, a: Inst, b: Inst) -> Rewrite {
        let (op, ty) = (data.op, data.ty);
        let w = ty.bits();
        if a == b {
            return if op == Op::Xor { self.zero_of(ty) } else { Rewrite::Value(a) };
        }
        if self.is_zero(b) {
            return if op == Op::And { self.zero_of(ty) } else { Rewrite::Value(a) };
        }
        if self.is_ones(b) {
            return match op {
                Op::And => Rewrite::Value(a),
                Op::Or => self.ones_of(ty),
                _ => Rewrite::Data(InstData::unary(Op::Not, data.sub, ty, a, 0)),
            };
        }
        // x op (not x)
        if self.complement_of(a) == Some(b) || self.complement_of(b) == Some(a) {
            return if op == Op::And { self.zero_of(ty) } else { self.ones_of(ty) };
        }
        match op {
            Op::Xor => {
                // (not x) ^ (not y)
                if let (Some(x), Some(y)) = (self.complement_of(a), self.complement_of(b)) {
                    return Rewrite::Data(InstData::binary(Op::Xor, data.sub, ty, x, y, 0));
                }
            }
            _ => {
                // Absorption: x & (x | y), x | (x & y).
                let dual = if op == Op::And { Op::Or } else { Op::And };
                for (x, other) in [(a, b), (b, a)] {
                    if self.op(other) == dual && self.func.args(other).contains(&x) {
                        return Rewrite::Value(x);
                    }
                }
                // De Morgan, when it saves an instruction: (not x) op (not y).
                if let (Some(x), Some(y)) = (self.complement_of(a), self.complement_of(b))
                    && self.single_use(a)
                    && self.single_use(b)
                {
                    let inner = self.make(inst, InstData::binary(dual, data.sub, ty, x, y, 0));
                    return Rewrite::Data(InstData::unary(Op::Not, data.sub, ty, inner, 0));
                }
            }
        }
        if w > 64 {
            if op == Op::Or {
                return self.or_as_concat(data, a, b);
            }
            return Keep;
        }
        let m = mask(w);
        if let Some(c) = self.konst(b) {
            // (x op c1) op c
            if let Some((x, c1)) = self.binary_const(a, op)
                && self.op(a) == op
            {
                let folded = match op {
                    Op::And => c1 & c,
                    Op::Or => c1 | c,
                    _ => c1 ^ c,
                };
                let folded = self.make_const(inst, ty, folded);
                return Rewrite::Data(InstData::binary(op, data.sub, ty, x, folded, 0));
            }
            match op {
                Op::And => {
                    // The mask keeps every bit that can be set.
                    if !self.known(a).zero & !c & m == 0 {
                        return Rewrite::Value(a);
                    }
                    // The mask drops every bit a sign extension added.
                    if let Some(x) = self.unary(a, Op::SExt)
                        && c <= mask(self.bits(x))
                    {
                        let extended = self.make(inst, InstData::unary(Op::ZExt, data.sub, ty, x, 0));
                        return if c == mask(self.bits(x)) {
                            Rewrite::Value(extended)
                        } else {
                            Rewrite::Data(InstData::binary(Op::And, data.sub, ty, extended, b, 0))
                        };
                    }
                }
                Op::Or => {
                    if c & !self.known(a).one == 0 {
                        return Rewrite::Value(a);
                    }
                }
                _ => {
                    // (not x) ^ c
                    if let Some(x) = self.complement_of(a) {
                        let flipped = self.make_const(inst, ty, !c & m);
                        return Rewrite::Data(InstData::binary(Op::Xor, data.sub, ty, x, flipped, 0));
                    }
                }
            }
            return Keep;
        }
        if op == Op::Or {
            return self.or_as_concat(data, a, b);
        }
        Keep
    }

    /// `x` when `value` is `not x` (of any lane width: `not` is bitwise).
    fn complement_of(&self, value: Inst) -> Option<Inst> {
        (self.op(value) == Op::Not).then(|| self.func.args(value)[0])
    }

    /// `(zext(h) << n) | zext(l)` with `l` of `n` bits and `h` of the remaining bits is
    /// `concat h, l`.
    fn or_as_concat(&mut self, data: &InstData, a: Inst, b: Inst) -> Rewrite {
        for (high, low) in [(a, b), (b, a)] {
            let Some((shifted, count)) = self.binary_const(high, Op::Shl) else { continue };
            let (Some(h), Some(l)) = (self.unary(shifted, Op::ZExt), self.unary(low, Op::ZExt)) else {
                continue;
            };
            if u64::from(self.bits(l)) == count && self.bits(h) + self.bits(l) == data.ty.bits() {
                return Self::bin(Op::Concat, data.ty, h, l);
            }
        }
        Keep
    }

    pub(super) fn shift(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        if !data.lane().is_scalar() {
            return Keep;
        }
        let ty = data.ty;
        let w = ty.bits();
        let a = self.func.args(inst)[0];
        if data.op == Op::Bswap {
            return match self.unary(a, Op::Bswap) {
                Some(x) => Rewrite::Value(x),
                None => Keep,
            };
        }
        let b = self.func.args(inst)[1];
        let Some(c) = self.konst(b) else { return Keep };
        let op = data.op;
        if matches!(op, Op::Rol | Op::Ror) {
            let c = (c % u64::from(w)) as u32;
            if c == 0 {
                return Rewrite::Value(a);
            }
            if w == 16 && c == 8 {
                return Self::un(Op::Bswap, ty, a);
            }
            // rot(rot(x, c1), c)
            if let Some((x, c1)) = self.binary_const(a, op) {
                let total = ((c1 % u64::from(w)) as u32 + c) % w;
                let count = self.make_count(inst, w, total);
                return Self::bin(op, ty, x, count);
            }
            return Keep;
        }
        if c == 0 {
            return Rewrite::Value(a);
        }
        if c >= u64::from(w) {
            if op != Op::AShr {
                return self.zero_of(ty);
            }
            if c > u64::from(w) - 1 {
                let count = self.make_count(inst, w, w - 1);
                return Self::bin(Op::AShr, ty, a, count);
            }
        }
        let c = c.min(u64::from(w) - 1) as u32;
        // Shifts of the same kind combine.
        if let Some((x, c1)) = self.binary_const(a, op) {
            let total = c1.saturating_add(u64::from(c));
            if total >= u64::from(w) && op != Op::AShr {
                return self.zero_of(ty);
            }
            let count = self.make_count(inst, w, total.min(u64::from(w) - 1) as u32);
            return Self::bin(op, ty, x, count);
        }
        if w > 64 {
            return Keep;
        }
        let m = mask(w);
        match op {
            Op::LShr => {
                // (x << c) >> c clears the top c bits.
                if let Some((x, c1)) = self.binary_const(a, Op::Shl)
                    && c1 == u64::from(c)
                {
                    let keep = self.make_const(inst, ty, m >> c);
                    return Self::bin(Op::And, ty, x, keep);
                }
                // (x / d) >> c
                if let Some((x, d)) = self.binary_const(a, Op::UDiv)
                    && d != 0
                    && d.leading_zeros() >= 64 - w + c
                {
                    let divisor = self.make_const(inst, ty, d << c);
                    return Self::bin(Op::UDiv, ty, x, divisor);
                }
            }
            Op::Shl => {
                // (x >> c) << c clears the low c bits.
                if let Some((x, c1)) = self.binary_const(a, Op::LShr)
                    && c1 == u64::from(c)
                {
                    let keep = self.make_const(inst, ty, m & !mask(c));
                    return Self::bin(Op::And, ty, x, keep);
                }
                // (x * c1) << c
                if let Some((x, c1)) = self.binary_const(a, Op::Mul) {
                    let factor = self.make_const(inst, ty, (c1 << c) & m);
                    return Self::bin(Op::Mul, ty, x, factor);
                }
            }
            _ => {
                // (x << c) >>s c sign-extends the low w - c bits.
                if let Some((x, c1)) = self.binary_const(a, Op::Shl)
                    && c1 == u64::from(c)
                    && matches!(w - c, 8 | 16 | 32)
                {
                    let low = self
                        .make(inst, InstData::unary(Op::Trunc, fd_ir::Sub::NONE, Ty::bits_of(w - c), x, 0));
                    return Self::un(Op::SExt, ty, low);
                }
                // The sign bit is known to be clear.
                if self.known(a).zero & (1 << (w - 1)) != 0 {
                    return Rewrite::Data(InstData::binary(Op::LShr, data.sub, ty, a, b, 0));
                }
            }
        }
        Keep
    }
}
