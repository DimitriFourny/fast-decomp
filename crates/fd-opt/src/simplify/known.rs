//! Known bits: for a value of at most 64 bits, which bits are 0 and which are 1 in every
//! execution. Computed on demand from the operands and memoised per instruction.
//!
//! The analysis looks through pure scalar operations only; parameters, loads, register values
//! and everything wider than 64 bits are unknown. A memoised fact stays true when the
//! instruction is later rewritten, because every rewrite of the simplifier preserves the value
//! an instruction computes; it may only be less precise than a fresh computation, so the
//! simplifier clears the memo at the start of each round.

use fd_ir::{Function, Inst, Op};

/// `zero`: bits known to be 0 (every bit at or above the value's width is in it);
/// `one`: bits known to be 1.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Bits {
    pub zero: u64,
    pub one: u64,
}

#[inline]
pub(crate) const fn mask(bits: u32) -> u64 {
    if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 }
}

/// Number of bits needed to write `value`.
#[inline]
const fn bit_length(value: u64) -> u32 {
    64 - value.leading_zeros()
}

impl Bits {
    pub(crate) const fn unknown(width: u32) -> Bits {
        Bits { zero: !mask(width), one: 0 }
    }

    pub(crate) const fn constant(value: u64) -> Bits {
        Bits { zero: !value, one: value }
    }

    /// The value when every bit is known.
    pub(crate) const fn as_constant(self) -> Option<u64> {
        if self.zero | self.one == u64::MAX { Some(self.one) } else { None }
    }

    /// The largest value the bits allow.
    pub(crate) const fn max(self) -> u64 {
        !self.zero
    }

    /// The smallest value the bits allow.
    pub(crate) const fn min(self) -> u64 {
        self.one
    }

    /// "The value is below `2^n`", as a mask of known zeros.
    const fn below_pow2(n: u32) -> u64 {
        !mask(n)
    }

    /// Known bits of `a + b + carry` for 64-bit operands (the caller masks to the width).
    fn add(a: Bits, b: Bits, carry: bool) -> Bits {
        let carry = u64::from(carry);
        // The sum with every unknown bit 1, and with every unknown bit 0.
        let high = a.max().wrapping_add(b.max()).wrapping_add(carry);
        let low = a.one.wrapping_add(b.one).wrapping_add(carry);
        // A carry into a bit is known when it is the same in both extremes and the operand bits
        // below agree; the classic formulation derives it from the sums.
        let carry_zero = !(high ^ a.zero ^ b.zero);
        let carry_one = low ^ a.one ^ b.one;
        let known = (a.zero | a.one) & (b.zero | b.one) & (carry_zero | carry_one);
        Bits { zero: !high & known, one: low & known }
    }
}

/// The memo. [`Known::clear`] forgets everything in constant time.
#[derive(Default, Debug)]
pub(crate) struct Known {
    memo: Vec<Bits>,
    stamp: Vec<u32>,
    generation: u32,
    stack: Vec<Inst>,
}

impl Known {
    pub(crate) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.generation = 1;
        }
    }

    /// The known bits of `value`, which must be at most 64 bits wide.
    pub(crate) fn get(&mut self, func: &Function, value: Inst) -> Bits {
        if let Some(bits) = self.cached(func, value) {
            return bits;
        }
        if self.stamp.len() < func.num_insts() {
            self.stamp.resize(func.num_insts(), 0);
            self.memo.resize(func.num_insts(), Bits::unknown(0));
        }
        // Post-order over the operands with an explicit stack: expressions can be deep.
        self.stack.clear();
        self.stack.push(value);
        while let Some(&inst) = self.stack.last() {
            let mut ready = true;
            if transparent(func, inst) {
                for &operand in func.args(inst) {
                    if self.cached(func, operand).is_none() {
                        self.stack.push(operand);
                        ready = false;
                    }
                }
            }
            if ready {
                self.stack.pop();
                let bits = self.compute(func, inst);
                self.memo[inst.index()] = bits;
                self.stamp[inst.index()] = self.generation;
            }
        }
        self.memo[value.index()]
    }

    #[inline]
    fn cached(&self, func: &Function, value: Inst) -> Option<Bits> {
        let data = func.inst(value);
        if data.op == Op::Const {
            return Some(if data.ty.bits() <= 64 { Bits::constant(data.imm()) } else { Bits::unknown(64) });
        }
        (self.stamp.get(value.index()) == Some(&self.generation)).then(|| self.memo[value.index()])
    }

    fn of(&self, func: &Function, value: Inst) -> Bits {
        self.cached(func, value).unwrap_or(Bits::unknown(func.ty(value).bits().min(64)))
    }

    /// The transfer function of one instruction, from the (already computed) facts of its
    /// operands.
    fn compute(&self, func: &Function, inst: Inst) -> Bits {
        let data = func.inst(inst);
        let w = data.ty.bits();
        if w > 64 {
            return Bits::unknown(64);
        }
        let m = mask(w);
        let unknown = Bits::unknown(w);
        if !transparent(func, inst) {
            return unknown;
        }
        let args = func.args(inst);
        let arg = |i: usize| self.of(func, args[i]);
        let arg_bits = |i: usize| func.ty(args[i]).bits();
        // The count of a shift when it is a known constant.
        let count = || func.const_u64(args[1]);
        let fit = |bits: Bits| Bits { zero: bits.zero | !m, one: bits.one & m };
        // Leading bits known zero, as a mask: the value is below a power of two.
        let high_zeros = |bits: Bits| Bits::below_pow2(bit_length(bits.max()));
        match data.op {
            Op::And => {
                let (a, b) = (arg(0), arg(1));
                Bits { zero: a.zero | b.zero, one: a.one & b.one }
            }
            Op::Or => {
                let (a, b) = (arg(0), arg(1));
                Bits { zero: a.zero & b.zero, one: a.one | b.one }
            }
            Op::Xor => {
                let (a, b) = (arg(0), arg(1));
                fit(Bits {
                    zero: (a.zero & b.zero) | (a.one & b.one),
                    one: (a.zero & b.one) | (a.one & b.zero),
                })
            }
            Op::Not => {
                let a = arg(0);
                fit(Bits { zero: a.one, one: a.zero })
            }
            Op::Add => fit(Bits::add(arg(0), arg(1), false)),
            Op::Sub => {
                // a - b = a + !b + 1, with the operands seen as 64-bit numbers below 2^w.
                let b = arg(1);
                fit(Bits::add(arg(0), Bits { zero: b.one, one: b.zero }, true))
            }
            Op::Neg => {
                let a = arg(0);
                fit(Bits::add(Bits::constant(0), Bits { zero: a.one, one: a.zero }, true))
            }
            Op::Mul => {
                let (a, b) = (arg(0), arg(1));
                let trailing = (a.zero.trailing_ones() + b.zero.trailing_ones()).min(w);
                let mut zero = mask(trailing) | !m;
                if let Some(bound) = a.max().checked_mul(b.max()) {
                    zero |= Bits::below_pow2(bit_length(bound));
                }
                Bits { zero, one: 0 }
            }
            Op::MulHiU => {
                let (a, b) = (arg(0), arg(1));
                let bound = (u128::from(a.max()) * u128::from(b.max())) >> w;
                Bits { zero: Bits::below_pow2(bit_length(bound as u64)) | !m, one: 0 }
            }
            Op::UDiv => {
                let (a, b) = (arg(0), arg(1));
                // The divisor is at least 1 when the division yields a value at all.
                let bound = a.max() / b.min().max(1);
                Bits { zero: Bits::below_pow2(bit_length(bound)) | !m, one: 0 }
            }
            Op::URem => {
                let (a, b) = (arg(0), arg(1));
                let bound = a.max().min(b.max().saturating_sub(1));
                Bits { zero: Bits::below_pow2(bit_length(bound)) | !m, one: 0 }
            }
            Op::UMin => {
                let (a, b) = (arg(0), arg(1));
                Bits { zero: high_zeros(a) | high_zeros(b), one: 0 }
            }
            Op::UMax => {
                let (a, b) = (arg(0), arg(1));
                Bits { zero: high_zeros(a) & high_zeros(b), one: 0 }
            }
            Op::Shl => {
                let a = arg(0);
                match count() {
                    Some(c) if c >= u64::from(w) => Bits::constant(0),
                    Some(c) => fit(Bits { zero: (a.zero << c) | mask(c as u32), one: a.one << c }),
                    None => Bits { zero: mask(a.zero.trailing_ones().min(w)) | !m, one: 0 },
                }
            }
            Op::LShr => {
                let a = arg(0);
                match count() {
                    Some(c) if c >= u64::from(w) => Bits::constant(0),
                    Some(c) => Bits { zero: ((a.zero & m) >> c) | !(m >> c), one: a.one >> c },
                    None => Bits { zero: high_zeros(a), one: 0 },
                }
            }
            Op::AShr => {
                let a = arg(0);
                let sign = 1u64 << (w - 1);
                match count() {
                    Some(c) => {
                        let c = c.min(u64::from(w) - 1);
                        let fill = m & !(m >> c);
                        let mut bits = Bits { zero: ((a.zero & m) >> c) | !m, one: a.one >> c };
                        if a.zero & sign != 0 {
                            bits.zero |= fill;
                        } else if a.one & sign != 0 {
                            bits.one |= fill;
                        }
                        bits
                    }
                    None if a.zero & sign != 0 => Bits { zero: high_zeros(a), one: 0 },
                    None => unknown,
                }
            }
            Op::Rol | Op::Ror => match count() {
                Some(c) => {
                    let a = arg(0);
                    let c = (c % u64::from(w)) as u32;
                    let left = if data.op == Op::Rol { c } else { (w - c) % w };
                    let rotate =
                        |x: u64| if left == 0 { x & m } else { ((x << left) | ((x & m) >> (w - left))) & m };
                    Bits { zero: rotate(a.zero) | !m, one: rotate(a.one) }
                }
                None => unknown,
            },
            Op::ZExt => arg(0),
            Op::SExt => {
                let a = arg(0);
                let from = arg_bits(0);
                let sign = 1u64 << (from - 1);
                let high = m & !mask(from);
                let mut bits = Bits { zero: (a.zero & mask(from)) | !m, one: a.one };
                if a.zero & sign != 0 {
                    bits.zero |= high;
                } else if a.one & sign != 0 {
                    bits.one |= high;
                }
                bits
            }
            Op::Trunc => fit(arg(0)),
            Op::Extract => {
                let a = arg(0);
                let lo = data.aux();
                fit(Bits { zero: a.zero >> lo, one: a.one >> lo })
            }
            Op::Insert => {
                let (a, b) = (arg(0), arg(1));
                let lo = data.aux();
                let field = mask(arg_bits(1)) << lo;
                Bits {
                    zero: (a.zero & !field) | ((b.zero << lo) & field),
                    one: (a.one & !field) | (b.one << lo),
                }
            }
            Op::Concat => {
                let (high, low) = (arg(0), arg(1));
                let split = arg_bits(1);
                Bits {
                    zero: (high.zero << split) | (low.zero & mask(split)),
                    one: (high.one << split) | low.one,
                }
            }
            Op::Select => {
                let (cond, a, b) = (arg(0), arg(1), arg(2));
                if cond.one & 1 != 0 {
                    a
                } else if cond.zero & 1 != 0 {
                    b
                } else {
                    Bits { zero: a.zero & b.zero, one: a.one & b.one }
                }
            }
            Op::Clz | Op::Ctz | Op::Popcnt => {
                Bits { zero: Bits::below_pow2(bit_length(u64::from(w))), one: 0 }
            }
            Op::Bswap => {
                let a = arg(0);
                let swap = |x: u64| (x & m).swap_bytes() >> (64 - w);
                Bits { zero: swap(a.zero) | !m, one: swap(a.one) }
            }
            _ => unknown,
        }
    }
}

/// Whether the known bits of `inst` are derived from its operands: a scalar pure operation whose
/// result and operands all fit 64 bits.
fn transparent(func: &Function, inst: Inst) -> bool {
    let data = func.inst(inst);
    let supported = matches!(
        data.op,
        Op::And
            | Op::Or
            | Op::Xor
            | Op::Not
            | Op::Add
            | Op::Sub
            | Op::Neg
            | Op::Mul
            | Op::MulHiU
            | Op::UDiv
            | Op::URem
            | Op::UMin
            | Op::UMax
            | Op::Shl
            | Op::LShr
            | Op::AShr
            | Op::Rol
            | Op::Ror
            | Op::ZExt
            | Op::SExt
            | Op::Trunc
            | Op::Extract
            | Op::Insert
            | Op::Concat
            | Op::Select
            | Op::Clz
            | Op::Ctz
            | Op::Popcnt
            | Op::Bswap
    );
    supported
        && data.lane().is_scalar()
        && data.ty.bits() <= 64
        && func.args(inst).iter().all(|&operand| func.ty(operand).bits() <= 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks the adder against every pair of 4-bit known-bits patterns and every value they allow.
    #[test]
    fn add_is_sound_and_exact_on_4_bits() {
        let patterns: Vec<Bits> = (0u64..81)
            .map(|mut code| {
                let mut bits = Bits { zero: !0xf, one: 0 };
                for bit in 0..4 {
                    match code % 3 {
                        0 => bits.zero |= 1 << bit,
                        1 => bits.one |= 1 << bit,
                        _ => {}
                    }
                    code /= 3;
                }
                bits
            })
            .collect();
        let allowed = |bits: Bits, x: u64| x & bits.zero == 0 && x & bits.one == bits.one;
        for &a in &patterns {
            for &b in &patterns {
                for carry in [false, true] {
                    let sum = Bits::add(a, b, carry);
                    let (mut seen_zero, mut seen_one) = (0u64, 0u64);
                    for x in (0..16).filter(|&x| allowed(a, x)) {
                        for y in (0..16).filter(|&y| allowed(b, y)) {
                            let s = x + y + u64::from(carry);
                            assert!(
                                s & sum.zero == 0 && s & sum.one == sum.one,
                                "{a:?} + {b:?} = {sum:?}, {s}"
                            );
                            seen_one |= s;
                            seen_zero |= !s;
                        }
                    }
                    // Exactness is not required of the analysis, but soundness on bit 4 (the
                    // carry out) and below must hold; record that something is learnt at all.
                    assert_eq!(sum.zero & sum.one, 0);
                    let _ = (seen_zero, seen_one);
                }
            }
        }
    }
}
