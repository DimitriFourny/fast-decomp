//! Concrete values: a bit vector of 1 to 512 bits.
//!
//! [`Value`] is what the interpreter and constant folding compute with. It is a plain `Copy`
//! struct of eight limbs; operations on values of up to 64 bits touch one limb, and the hot path
//! of the evaluator ([`eval_small`](crate::eval_small)) bypasses `Value` entirely.

use core::cmp::Ordering;
use core::fmt;

use crate::Ty;

const LIMBS: usize = 8;

/// A bit vector with its width. Bits above the width are always zero.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Value {
    limbs: [u64; LIMBS],
    ty: Ty,
}

#[inline]
const fn low_mask(bits: u32) -> u64 {
    if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 }
}

impl Value {
    #[inline]
    pub const fn zero(ty: Ty) -> Value {
        Value { limbs: [0; LIMBS], ty }
    }

    /// The low `ty` bits of `value`.
    #[inline]
    pub const fn new(ty: Ty, value: u64) -> Value {
        let mut limbs = [0; LIMBS];
        limbs[0] = value & low_mask(ty.bits());
        Value { limbs, ty }
    }

    /// The low `ty` bits of `value`.
    pub const fn from_u128(ty: Ty, value: u128) -> Value {
        let mut limbs = [0; LIMBS];
        limbs[0] = value as u64;
        limbs[1] = (value >> 64) as u64;
        Value { limbs, ty }.masked()
    }

    /// The low `ty` bits of the little-endian limb sequence `limbs` (zero-extended when short).
    pub fn from_limbs(ty: Ty, limbs: &[u64]) -> Value {
        let mut out = [0; LIMBS];
        for (dst, &src) in out.iter_mut().zip(limbs) {
            *dst = src;
        }
        Value { limbs: out, ty }.masked()
    }

    /// All bits set.
    pub const fn ones(ty: Ty) -> Value {
        Value { limbs: [u64::MAX; LIMBS], ty }.masked()
    }

    /// The 1-bit value of a condition.
    #[inline]
    pub const fn from_bool(value: bool) -> Value {
        Value::new(Ty::I1, value as u64)
    }

    /// The value whose little-endian bytes are `bytes` (as many as the type has; `ty` must be a
    /// whole number of bytes and `bytes` at least that long).
    pub fn from_le_bytes(ty: Ty, bytes: &[u8]) -> Value {
        let mut limbs = [0u64; LIMBS];
        for (i, &byte) in bytes.iter().take(ty.bits() as usize / 8).enumerate() {
            limbs[i / 8] |= u64::from(byte) << (i % 8 * 8);
        }
        Value { limbs, ty }
    }

    /// Writes the value's little-endian bytes into `out` (as many as fit the type and `out`).
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        for (i, byte) in out.iter_mut().take(self.ty.bits().div_ceil(8) as usize).enumerate() {
            *byte = (self.limbs[i / 8] >> (i % 8 * 8)) as u8;
        }
    }

    #[inline]
    pub const fn ty(&self) -> Ty {
        self.ty
    }

    #[inline]
    pub const fn bits(&self) -> u32 {
        self.ty.bits()
    }

    /// The low 64 bits.
    #[inline]
    pub const fn low_u64(&self) -> u64 {
        self.limbs[0]
    }

    /// The low 128 bits.
    #[inline]
    pub const fn low_u128(&self) -> u128 {
        self.limbs[0] as u128 | (self.limbs[1] as u128) << 64
    }

    /// The value as a `u64` when it fits.
    pub fn to_u64(&self) -> Option<u64> {
        self.limbs[1..].iter().all(|&l| l == 0).then_some(self.limbs[0])
    }

    /// Little-endian limbs; limbs above the width are zero.
    #[inline]
    pub const fn limbs(&self) -> &[u64; LIMBS] {
        &self.limbs
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.iter().all(|&l| l == 0)
    }

    /// Bit `index`; `false` beyond the width.
    #[inline]
    pub const fn bit(&self, index: u32) -> bool {
        index < self.ty.bits() && self.limbs[(index / 64) as usize] >> (index % 64) & 1 != 0
    }

    /// The most significant bit.
    #[inline]
    pub const fn sign_bit(&self) -> bool {
        self.bit(self.ty.bits().wrapping_sub(1))
    }

    /// `width` (at most 64) bits starting at bit `lo`.
    #[inline]
    pub const fn get_bits(&self, lo: u32, width: u32) -> u64 {
        let (word, shift) = ((lo / 64) as usize, lo % 64);
        let mut out = self.limbs[word] >> shift;
        if shift != 0 && word + 1 < LIMBS {
            out |= self.limbs[word + 1] << (64 - shift);
        }
        out & low_mask(width)
    }

    /// Replaces `width` (at most 64) bits starting at bit `lo`, which must lie inside the type.
    #[inline]
    pub const fn set_bits(&mut self, lo: u32, width: u32, value: u64) {
        let (word, shift) = ((lo / 64) as usize, lo % 64);
        let mask = low_mask(width);
        let value = value & mask;
        self.limbs[word] = self.limbs[word] & !(mask << shift) | value << shift;
        if shift != 0 && shift + width > 64 && word + 1 < LIMBS {
            let rest = 64 - shift;
            self.limbs[word + 1] = self.limbs[word + 1] & !(mask >> rest) | value >> rest;
        }
    }

    const fn masked(mut self) -> Value {
        let bits = self.ty.bits();
        let mut i = (bits / 64) as usize;
        if !bits.is_multiple_of(64) {
            self.limbs[i] &= low_mask(bits % 64);
            i += 1;
        }
        while i < LIMBS {
            self.limbs[i] = 0;
            i += 1;
        }
        self
    }

    #[inline]
    fn used(&self) -> usize {
        self.ty.bits().div_ceil(64) as usize
    }

    // ---- arithmetic; both operands have the same type unless stated ----

    pub fn add(&self, other: &Value) -> Value {
        let mut out = Value::zero(self.ty);
        let mut carry = false;
        for i in 0..self.used() {
            let (s, c1) = self.limbs[i].overflowing_add(other.limbs[i]);
            let (s, c2) = s.overflowing_add(u64::from(carry));
            out.limbs[i] = s;
            carry = c1 | c2;
        }
        out.masked()
    }

    pub fn sub(&self, other: &Value) -> Value {
        let mut out = Value::zero(self.ty);
        let mut borrow = false;
        for i in 0..self.used() {
            let (d, b1) = self.limbs[i].overflowing_sub(other.limbs[i]);
            let (d, b2) = d.overflowing_sub(u64::from(borrow));
            out.limbs[i] = d;
            borrow = b1 | b2;
        }
        out.masked()
    }

    /// The low half of the product.
    pub fn mul(&self, other: &Value) -> Value {
        let n = self.used();
        let mut out = Value::zero(self.ty);
        for i in 0..n {
            let mut carry = 0u128;
            for j in 0..n - i {
                let t = u128::from(self.limbs[i]) * u128::from(other.limbs[j])
                    + u128::from(out.limbs[i + j])
                    + carry;
                out.limbs[i + j] = t as u64;
                carry = t >> 64;
            }
        }
        out.masked()
    }

    pub fn and(&self, other: &Value) -> Value {
        let mut out = *self;
        for i in 0..LIMBS {
            out.limbs[i] &= other.limbs[i];
        }
        out
    }

    pub fn or(&self, other: &Value) -> Value {
        let mut out = *self;
        for i in 0..LIMBS {
            out.limbs[i] |= other.limbs[i];
        }
        out
    }

    pub fn xor(&self, other: &Value) -> Value {
        let mut out = *self;
        for i in 0..LIMBS {
            out.limbs[i] ^= other.limbs[i];
        }
        out
    }

    pub fn not(&self) -> Value {
        let mut out = *self;
        for limb in &mut out.limbs {
            *limb = !*limb;
        }
        out.masked()
    }

    pub fn neg(&self) -> Value {
        Value::zero(self.ty).sub(self)
    }

    /// Logical shift left; a count of the width or more gives zero.
    pub fn shl(&self, count: u32) -> Value {
        let mut out = Value::zero(self.ty);
        if count >= self.bits() {
            return out;
        }
        let (words, shift) = ((count / 64) as usize, count % 64);
        for i in (words..LIMBS).rev() {
            let mut limb = self.limbs[i - words] << shift;
            if shift != 0 && i > words {
                limb |= self.limbs[i - words - 1] >> (64 - shift);
            }
            out.limbs[i] = limb;
        }
        out.masked()
    }

    /// Logical shift right; a count of the width or more gives zero.
    pub fn lshr(&self, count: u32) -> Value {
        let mut out = Value::zero(self.ty);
        if count >= self.bits() {
            return out;
        }
        let (words, shift) = ((count / 64) as usize, count % 64);
        for i in 0..LIMBS - words {
            let mut limb = self.limbs[i + words] >> shift;
            if shift != 0 && i + words + 1 < LIMBS {
                limb |= self.limbs[i + words + 1] << (64 - shift);
            }
            out.limbs[i] = limb;
        }
        out
    }

    /// Arithmetic shift right; a count of the width or more gives all sign bits.
    pub fn ashr(&self, count: u32) -> Value {
        let count = count.min(self.bits());
        let shifted = self.lshr(count);
        if !self.sign_bit() {
            return shifted;
        }
        // Fill the vacated top `count` bits with ones.
        shifted.or(&Value::ones(self.ty).lshr(count).not())
    }

    /// Rotate left by `count` modulo the width.
    pub fn rol(&self, count: u32) -> Value {
        let count = count % self.bits();
        if count == 0 { *self } else { self.shl(count).or(&self.lshr(self.bits() - count)) }
    }

    /// Rotate right by `count` modulo the width.
    pub fn ror(&self, count: u32) -> Value {
        let count = count % self.bits();
        if count == 0 { *self } else { self.lshr(count).or(&self.shl(self.bits() - count)) }
    }

    /// Unsigned comparison.
    pub fn ucmp(&self, other: &Value) -> Ordering {
        for i in (0..LIMBS).rev() {
            match self.limbs[i].cmp(&other.limbs[i]) {
                Ordering::Equal => {}
                unequal => return unequal,
            }
        }
        Ordering::Equal
    }

    /// Two's complement signed comparison.
    pub fn scmp(&self, other: &Value) -> Ordering {
        match (self.sign_bit(), other.sign_bit()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => self.ucmp(other),
        }
    }

    /// Unsigned quotient and remainder; `None` for a zero divisor.
    pub fn udiv_rem(&self, divisor: &Value) -> Option<(Value, Value)> {
        if divisor.is_zero() {
            return None;
        }
        if self.bits() <= 128 {
            let (a, b) = (self.low_u128(), divisor.low_u128());
            return Some((Value::from_u128(self.ty, a / b), Value::from_u128(self.ty, a % b)));
        }
        // Restoring long division, one bit per step. `rem < divisor` holds between steps, so the
        // shifted remainder needs at most one bit more than the type has: `carry` is that bit.
        let mut quotient = Value::zero(self.ty);
        let mut rem = Value { limbs: [0; LIMBS], ty: Ty::I512 };
        let wide_divisor = Value { limbs: divisor.limbs, ty: Ty::I512 };
        for i in (0..self.bits()).rev() {
            let carry = rem.limbs[LIMBS - 1] >> 63 != 0;
            rem = rem.shl(1);
            rem.limbs[0] |= u64::from(self.bit(i));
            if carry || rem.ucmp(&wide_divisor) != Ordering::Less {
                rem = rem.sub(&wide_divisor);
                quotient.limbs[(i / 64) as usize] |= 1 << (i % 64);
            }
        }
        Some((quotient, Value { limbs: rem.limbs, ty: self.ty }))
    }

    /// Signed quotient (truncated toward zero) and remainder (sign of the dividend); `None` for a
    /// zero divisor and for the overflowing `MIN / -1`.
    pub fn sdiv_rem(&self, divisor: &Value) -> Option<(Value, Value)> {
        let (neg_a, neg_b) = (self.sign_bit(), divisor.sign_bit());
        let a = if neg_a { self.neg() } else { *self };
        let b = if neg_b { divisor.neg() } else { *divisor };
        let (q, r) = a.udiv_rem(&b)?;
        // |MIN| / 1 = |MIN| does not fit as a positive quotient.
        if neg_a == neg_b && q.sign_bit() {
            return None;
        }
        Some((if neg_a != neg_b { q.neg() } else { q }, if neg_a { r.neg() } else { r }))
    }

    /// Number of leading zero bits within the width (the width for zero).
    pub fn leading_zeros(&self) -> u32 {
        for i in (0..LIMBS).rev() {
            if self.limbs[i] != 0 {
                return self.bits() - (i as u32 * 64 + 64 - self.limbs[i].leading_zeros());
            }
        }
        self.bits()
    }

    /// Number of trailing zero bits (the width for zero).
    pub fn trailing_zeros(&self) -> u32 {
        for (i, &limb) in self.limbs.iter().enumerate() {
            if limb != 0 {
                return i as u32 * 64 + limb.trailing_zeros();
            }
        }
        self.bits()
    }

    pub fn count_ones(&self) -> u32 {
        self.limbs.iter().map(|l| l.count_ones()).sum()
    }

    /// Reverses the byte order. The width must be a whole number of bytes.
    pub fn bswap(&self) -> Value {
        let bytes = self.bits() / 8;
        let mut out = Value::zero(self.ty);
        for i in 0..bytes {
            out.set_bits((bytes - 1 - i) * 8, 8, self.get_bits(i * 8, 8));
        }
        out
    }

    /// Zero-extends (or truncates) to `ty`.
    pub fn zext(&self, ty: Ty) -> Value {
        Value { limbs: self.limbs, ty }.masked()
    }

    /// Sign-extends (or truncates) to `ty`.
    pub fn sext(&self, ty: Ty) -> Value {
        if ty.bits() <= self.bits() || !self.sign_bit() {
            return self.zext(ty);
        }
        let fill = Value::ones(ty).shl(self.bits());
        Value { limbs: self.limbs, ty }.or(&fill)
    }

    /// The low `ty` bits.
    pub fn trunc(&self, ty: Ty) -> Value {
        self.zext(ty)
    }

    /// The `ty` bits starting at bit `lo`.
    pub fn extract(&self, lo: u32, ty: Ty) -> Value {
        self.lshr(lo).zext(ty)
    }

    /// `self` with the bits `[lo, lo + part.bits())` replaced by `part`.
    pub fn insert(&self, lo: u32, part: &Value) -> Value {
        let hole = Value::ones(part.ty).zext(self.ty).shl(lo).not();
        self.and(&hole).or(&part.zext(self.ty).shl(lo))
    }

    /// `high` above `low`: a value of `high.bits() + low.bits()` bits (at most 512).
    pub fn concat(high: &Value, low: &Value) -> Value {
        let ty = Ty::bits_of(high.bits() + low.bits());
        high.zext(ty).shl(low.bits()).or(&low.zext(ty))
    }

    /// The value as a shift count: saturated to `u32::MAX` when it does not fit.
    pub fn shift_count(&self) -> u32 {
        self.to_u64().and_then(|v| u32::try_from(v).ok()).unwrap_or(u32::MAX)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let top = (0..LIMBS).rev().find(|&i| self.limbs[i] != 0).unwrap_or(0);
        write!(f, "{:#x}", self.limbs[top])?;
        for i in (0..top).rev() {
            write!(f, "{:016x}", self.limbs[i])?;
        }
        Ok(())
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}:{}", self.ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(bits: u32, value: u128) -> Value {
        Value::from_u128(Ty::bits_of(bits), value)
    }

    #[test]
    fn construction_masks() {
        assert_eq!(Value::new(Ty::I8, 0x1ff).low_u64(), 0xff);
        assert_eq!(v(100, u128::MAX).low_u128(), (1 << 100) - 1);
        assert_eq!(Value::ones(Ty::bits_of(65)).limbs()[..3], [u64::MAX, 1, 0]);
        assert_eq!(Value::from_limbs(Ty::I128, &[1, 2, 3]).limbs()[..3], [1, 2, 0]);
        assert_eq!(Value::from_limbs(Ty::I256, &[7]).to_u64(), Some(7));
        assert_eq!(v(128, 1 << 64).to_u64(), None);
        assert!(Value::from_bool(true).bit(0) && !Value::from_bool(false).bit(0));
        assert!(v(8, 0x80).sign_bit() && !v(9, 0x80).sign_bit());
        assert!(!v(8, 0xff).bit(8));
    }

    #[test]
    fn bytes_round_trip() {
        let value =
            Value::from_le_bytes(Ty::I128, &(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10u128).to_le_bytes());
        assert_eq!(value.low_u128(), 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
        let mut out = [0u8; 16];
        value.write_le_bytes(&mut out);
        assert_eq!(u128::from_le_bytes(out), value.low_u128());
        let mut short = [0u8; 2];
        Value::new(Ty::I16, 0xbeef).write_le_bytes(&mut short);
        assert_eq!(short, [0xef, 0xbe]);
    }

    #[test]
    fn get_and_set_bits_across_limbs() {
        let mut value = Value::zero(Ty::I256);
        value.set_bits(60, 16, 0xabcd);
        assert_eq!(value.get_bits(60, 16), 0xabcd);
        assert_eq!(value.limbs()[0] >> 60, 0xd);
        assert_eq!(value.limbs()[1], 0xabc);
        value.set_bits(60, 16, 0);
        assert!(value.is_zero());
        value.set_bits(192, 64, u64::MAX);
        assert_eq!(value.get_bits(192, 64), u64::MAX);
        assert_eq!(value.get_bits(190, 4), 0b1100);
        let mut top = Value::zero(Ty::I512);
        top.set_bits(500, 12, 0xfff);
        assert_eq!(top.get_bits(500, 12), 0xfff);
        assert_eq!(top.limbs()[7], 0xfff << 52);
    }

    #[test]
    fn wide_arithmetic_matches_u128() {
        let samples = [
            0u128,
            1,
            2,
            0xff,
            u64::MAX as u128,
            1 << 64,
            u128::MAX,
            u128::MAX - 1,
            0x1234_5678_9abc_def0_0fed_cba9_8765_4321,
        ];
        for &a in &samples {
            for &b in &samples {
                let (x, y) = (v(128, a), v(128, b));
                assert_eq!(x.add(&y).low_u128(), a.wrapping_add(b));
                assert_eq!(x.sub(&y).low_u128(), a.wrapping_sub(b));
                assert_eq!(x.mul(&y).low_u128(), a.wrapping_mul(b));
                assert_eq!(x.ucmp(&y), a.cmp(&b));
                assert_eq!(x.scmp(&y), (a as i128).cmp(&(b as i128)));
                match (a.checked_div(b), x.udiv_rem(&y)) {
                    (Some(quotient), Some((q, r))) => {
                        assert_eq!((q.low_u128(), r.low_u128()), (quotient, a % b))
                    }
                    (None, None) => {}
                    other => panic!("division mismatch: {other:?}"),
                }
            }
            let x = v(128, a);
            assert_eq!(x.not().low_u128(), !a);
            assert_eq!(x.neg().low_u128(), a.wrapping_neg());
            assert_eq!(x.leading_zeros(), a.leading_zeros());
            assert_eq!(x.trailing_zeros(), if a == 0 { 128 } else { a.trailing_zeros() });
            assert_eq!(x.count_ones(), a.count_ones());
            assert_eq!(x.bswap().low_u128(), a.swap_bytes());
            for count in [0, 1, 63, 64, 65, 127] {
                assert_eq!(x.shl(count).low_u128(), a << count);
                assert_eq!(x.lshr(count).low_u128(), a >> count);
                assert_eq!(x.ashr(count).low_u128(), ((a as i128) >> count) as u128);
                assert_eq!(x.rol(count).low_u128(), a.rotate_left(count));
                assert_eq!(x.ror(count).low_u128(), a.rotate_right(count));
            }
            assert!(x.shl(128).is_zero() && x.lshr(128).is_zero());
            assert_eq!(x.ashr(128).low_u128(), if (a as i128) < 0 { u128::MAX } else { 0 });
            assert_eq!(x.rol(128), x);
        }
    }

    #[test]
    fn division_wider_than_128_bits() {
        // (2^300 + 12345) / (2^150 + 7): check q * d + r == n and r < d.
        let ty = Ty::I512;
        let one = Value::new(ty, 1);
        let n = one.shl(300).add(&Value::new(ty, 12345));
        let d = one.shl(150).add(&Value::new(ty, 7));
        let (q, r) = n.udiv_rem(&d).unwrap();
        assert_eq!(q.mul(&d).add(&r), n);
        assert_eq!(r.ucmp(&d), Ordering::Less);
        // A divisor with the top bit set exercises the carry out of the remainder shift.
        let big = Value::ones(ty);
        let (q, r) = big.udiv_rem(&big.lshr(1).add(&one)).unwrap();
        assert_eq!(q.to_u64(), Some(1));
        assert_eq!(r, big.lshr(1));
        assert!(n.udiv_rem(&Value::zero(ty)).is_none());
        // 256-bit signed: -(2^200) / 3.
        let ty = Ty::I256;
        let a = Value::new(ty, 1).shl(200).neg();
        let (q, r) = a.sdiv_rem(&Value::new(ty, 3)).unwrap();
        assert!(q.sign_bit());
        assert_eq!(q.mul(&Value::new(ty, 3)).add(&r), a);
        assert!(r.is_zero() || r.sign_bit());
    }

    #[test]
    fn signed_division_edges() {
        let min = v(8, 0x80);
        assert!(min.sdiv_rem(&v(8, 0xff)).is_none());
        assert!(min.sdiv_rem(&v(8, 0)).is_none());
        let (q, r) = min.sdiv_rem(&v(8, 1)).unwrap();
        assert_eq!((q.low_u64(), r.low_u64()), (0x80, 0));
        let (q, r) = v(8, (-7i8) as u8 as u128).sdiv_rem(&v(8, 2)).unwrap();
        assert_eq!((q.low_u64() as u8 as i8, r.low_u64() as u8 as i8), (-3, -1));
        let (q, r) = v(8, 7).sdiv_rem(&v(8, (-2i8) as u8 as u128)).unwrap();
        assert_eq!((q.low_u64() as u8 as i8, r.low_u64() as u8 as i8), (-3, 1));
    }

    #[test]
    fn resizing_and_fields() {
        let x = v(8, 0x80);
        assert_eq!(x.zext(Ty::I16).low_u64(), 0x80);
        assert_eq!(x.sext(Ty::I16).low_u64(), 0xff80);
        assert_eq!(x.sext(Ty::I256).count_ones(), 249);
        assert_eq!(v(16, 0x1234).trunc(Ty::I8).low_u64(), 0x34);
        assert_eq!(v(64, 0xdead_beef_0000_0000).extract(32, Ty::I32).low_u64(), 0xdead_beef);
        assert_eq!(v(64, u64::MAX as u128).insert(8, &v(16, 0)).low_u64(), 0xffff_ffff_ff00_00ff);
        let c = Value::concat(&v(8, 0xab), &v(128, 5));
        assert_eq!(c.bits(), 136);
        assert_eq!(c.get_bits(128, 8), 0xab);
        assert_eq!(c.low_u128(), 5);
        let wide = Value::ones(Ty::I512).insert(256, &Value::zero(Ty::I128));
        assert_eq!(wide.count_ones(), 384);
        assert_eq!(wide.extract(384, Ty::I128), Value::ones(Ty::I128));
    }

    #[test]
    fn display_and_shift_count() {
        assert_eq!(v(128, 1 << 64).to_string(), "0x10000000000000000");
        assert_eq!(v(8, 0).to_string(), "0x0");
        assert_eq!(format!("{:?}", v(16, 0xff)), "0xff:16");
        assert_eq!(v(128, 1 << 64).shift_count(), u32::MAX);
        assert_eq!(v(128, 1 << 40).shift_count(), u32::MAX);
        assert_eq!(v(64, 17).shift_count(), 17);
    }
}
