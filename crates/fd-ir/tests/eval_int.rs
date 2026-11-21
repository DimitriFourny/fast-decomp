//! `eval` on integer ops: every op at widths 1, 8, 16, 32, 64 and 128 on edge values against
//! straightforward `u128`/`i128` reference computations, and at 256/512 bits against a bit-serial
//! reference.

use fd_ir::{FToIMode, IntCC, Lane, Op, Sub, TrapKind, Ty, Value, eval, eval_small};

const WIDTHS: [u32; 6] = [1, 8, 16, 32, 64, 128];

fn ty(bits: u32) -> Ty {
    Ty::new(bits).unwrap()
}

fn mask(bits: u32) -> u128 {
    if bits == 128 { u128::MAX } else { (1 << bits) - 1 }
}

fn val(bits: u32, value: u128) -> Value {
    Value::from_u128(ty(bits), value)
}

/// Sign-extends the low `bits` of `value`.
fn sx(value: u128, bits: u32) -> i128 {
    ((value << (128 - bits)) as i128) >> (128 - bits)
}

/// Edge values of a width: around zero, around the sign bit, around the maximum, bit patterns.
fn edges(bits: u32) -> Vec<u128> {
    let m = mask(bits);
    let msb = 1u128 << (bits - 1);
    let mut values =
        vec![0, 1, 2, 3, 7, m, m.wrapping_sub(1), m.wrapping_sub(2), msb, msb.wrapping_sub(1), msb + 1];
    values.extend([0x5555_5555_5555_5555_5555_5555_5555_5555, 0xaaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa]);
    values.extend([
        0x0123_4567_89ab_cdef_fedc_ba98_7654_3210,
        0x8000_0000_0000_0000,
        0xffff_ffff,
        0x1_0000_0000,
    ]);
    let mut values: Vec<u128> = values.into_iter().map(|v| v & m).collect();
    values.sort_unstable();
    values.dedup();
    values
}

/// Runs `eval`, and `eval_small` too when everything fits 64 bits, checking that they agree.
fn ev(op: Op, sub: Sub, result: Ty, aux: u32, args: &[Value]) -> Result<Value, TrapKind> {
    let general = eval(op, sub, result, aux, args, &[]);
    if sub.lane().is_scalar() && result.bits() <= 64 && args.iter().all(|a| a.bits() <= 64) {
        let get = |i: usize| args.get(i).map_or(0, Value::low_u64);
        let arg_ty = |i: usize| args.get(i).map_or(Ty::I1, Value::ty);
        let small = eval_small(op, sub, result, aux, get(0), get(1), get(2), arg_ty(0), arg_ty(1));
        assert_eq!(
            small.map(|v| Value::new(result, v)),
            general,
            "{op:?} small/general disagree on {args:?}"
        );
    }
    if let Ok(value) = general {
        assert_eq!(value.ty(), result, "{op:?} result type");
    }
    general
}

fn binary(op: Op, bits: u32, a: u128, b: u128) -> Result<u128, TrapKind> {
    ev(op, Sub::NONE, ty(bits), 0, &[val(bits, a), val(bits, b)]).map(|v| v.low_u128())
}

fn unary(op: Op, bits: u32, a: u128) -> u128 {
    ev(op, Sub::NONE, ty(bits), 0, &[val(bits, a)]).unwrap().low_u128()
}

/// High half of the unsigned 128x128 product, by 64-bit schoolbook multiplication.
fn mulhi_u128(a: u128, b: u128) -> u128 {
    let (a0, a1, b0, b1) = (a & mask(64), a >> 64, b & mask(64), b >> 64);
    let low = a0 * b0;
    let mid1 = a1 * b0 + (low >> 64);
    let mid2 = a0 * b1 + (mid1 & mask(64));
    a1 * b1 + (mid1 >> 64) + (mid2 >> 64)
}

#[test]
fn binary_arithmetic_and_logic() {
    for bits in WIDTHS {
        let m = mask(bits);
        for &a in &edges(bits) {
            for &b in &edges(bits) {
                let ctx = format!("width {bits}, a={a:#x}, b={b:#x}");
                let (sa, sb) = (sx(a, bits), sx(b, bits));
                assert_eq!(binary(Op::Add, bits, a, b), Ok(a.wrapping_add(b) & m), "add {ctx}");
                assert_eq!(binary(Op::Sub, bits, a, b), Ok(a.wrapping_sub(b) & m), "sub {ctx}");
                assert_eq!(binary(Op::Mul, bits, a, b), Ok(a.wrapping_mul(b) & m), "mul {ctx}");
                assert_eq!(binary(Op::And, bits, a, b), Ok(a & b), "and {ctx}");
                assert_eq!(binary(Op::Or, bits, a, b), Ok(a | b), "or {ctx}");
                assert_eq!(binary(Op::Xor, bits, a, b), Ok(a ^ b), "xor {ctx}");
                assert_eq!(binary(Op::UMin, bits, a, b), Ok(a.min(b)), "umin {ctx}");
                assert_eq!(binary(Op::UMax, bits, a, b), Ok(a.max(b)), "umax {ctx}");
                assert_eq!(binary(Op::SMin, bits, a, b), Ok(sa.min(sb) as u128 & m), "smin {ctx}");
                assert_eq!(binary(Op::SMax, bits, a, b), Ok(sa.max(sb) as u128 & m), "smax {ctx}");

                let (hi_u, hi_s) = if bits < 128 {
                    ((a * b) >> bits, (sa.wrapping_mul(sb) >> bits) as u128 & m)
                } else {
                    let unsigned = mulhi_u128(a, b);
                    // Signed high half from the unsigned one: subtract the other operand for each negative one.
                    let correction = (if sa < 0 { b } else { 0 }).wrapping_add(if sb < 0 { a } else { 0 });
                    (unsigned, unsigned.wrapping_sub(correction))
                };
                assert_eq!(binary(Op::MulHiU, bits, a, b), Ok(hi_u), "mulhiu {ctx}");
                assert_eq!(binary(Op::MulHiS, bits, a, b), Ok(hi_s), "mulhis {ctx}");

                // Saturating arithmetic: exact result clamped to the range.
                let add_u = a.checked_add(b).filter(|&s| s <= m).unwrap_or(m);
                assert_eq!(binary(Op::AddSatU, bits, a, b), Ok(add_u), "addsatu {ctx}");
                assert_eq!(binary(Op::SubSatU, bits, a, b), Ok(a.saturating_sub(b)), "subsatu {ctx}");
                let (min, max) = (sx(1 << (bits - 1), bits), sx(m >> 1, bits));
                let clamp = |exact: Option<i128>, positive_overflow: bool| match exact {
                    Some(v) => v.clamp(min, max) as u128 & m,
                    None => (if positive_overflow { max } else { min }) as u128 & m,
                };
                assert_eq!(
                    binary(Op::AddSatS, bits, a, b),
                    Ok(clamp(sa.checked_add(sb), sa > 0)),
                    "addsats {ctx}"
                );
                assert_eq!(
                    binary(Op::SubSatS, bits, a, b),
                    Ok(clamp(sa.checked_sub(sb), sa >= 0)),
                    "subsats {ctx}"
                );
            }
        }
    }
}

#[test]
fn division_and_its_traps() {
    for bits in WIDTHS {
        let m = mask(bits);
        let min = sx(1 << (bits - 1), bits);
        for &a in &edges(bits) {
            for &b in &edges(bits) {
                let ctx = format!("width {bits}, a={a:#x}, b={b:#x}");
                let (sa, sb) = (sx(a, bits), sx(b, bits));
                let unsigned =
                    |f: fn(u128, u128) -> u128| if b == 0 { Err(TrapKind::DivideError) } else { Ok(f(a, b)) };
                assert_eq!(binary(Op::UDiv, bits, a, b), unsigned(|a, b| a / b), "udiv {ctx}");
                assert_eq!(binary(Op::URem, bits, a, b), unsigned(|a, b| a % b), "urem {ctx}");
                let overflow = sa == min && sb == -1;
                let signed = |f: fn(i128, i128) -> i128| {
                    if sb == 0 || overflow { Err(TrapKind::DivideError) } else { Ok(f(sa, sb) as u128 & m) }
                };
                assert_eq!(binary(Op::SDiv, bits, a, b), signed(|a, b| a / b), "sdiv {ctx}");
                assert_eq!(binary(Op::SRem, bits, a, b), signed(|a, b| a % b), "srem {ctx}");
            }
        }
    }
}

#[test]
fn shifts_and_rotates() {
    for bits in WIDTHS {
        let m = mask(bits);
        for &a in &edges(bits) {
            // Counts as values of the same type, and as 8-bit and 128-bit values.
            let mut counts: Vec<(u32, u128)> = edges(bits).into_iter().map(|c| (bits, c)).collect();
            counts.extend([0, 1, 7, 8, 31, 32, 63, 64, 65, 127, 128, 200, 255].map(|c| (8, c)));
            counts.extend([0, 5, 64, 127, 128, 129, 1 << 64, u128::MAX].map(|c| (128, c)));
            for (count_bits, count) in counts {
                let ctx = format!("width {bits}, a={a:#x}, count={count} ({count_bits} bits)");
                let run = |op| {
                    ev(op, Sub::NONE, ty(bits), 0, &[val(bits, a), val(count_bits, count)])
                        .unwrap()
                        .low_u128()
                };
                let big = count >= u128::from(bits);
                let n = count as u32;
                assert_eq!(run(Op::Shl), if big { 0 } else { (a << n) & m }, "shl {ctx}");
                assert_eq!(run(Op::LShr), if big { 0 } else { a >> n }, "lshr {ctx}");
                let fill = if sx(a, bits) < 0 { m } else { 0 };
                assert_eq!(
                    run(Op::AShr),
                    if big { fill } else { (sx(a, bits) >> n) as u128 & m },
                    "ashr {ctx}"
                );
                let r = (count % u128::from(bits)) as u32;
                let rol = if r == 0 { a } else { ((a << r) | (a >> (bits - r))) & m };
                let ror = if r == 0 { a } else { ((a >> r) | (a << (bits - r))) & m };
                assert_eq!(run(Op::Rol), rol, "rol {ctx}");
                assert_eq!(run(Op::Ror), ror, "ror {ctx}");
            }
        }
    }
}

#[test]
fn unary_ops() {
    for bits in WIDTHS {
        let m = mask(bits);
        for &a in &edges(bits) {
            let ctx = format!("width {bits}, a={a:#x}");
            assert_eq!(unary(Op::Not, bits, a), !a & m, "not {ctx}");
            assert_eq!(unary(Op::Neg, bits, a), a.wrapping_neg() & m, "neg {ctx}");
            assert_eq!(unary(Op::Clz, bits, a), u128::from(a.leading_zeros() - (128 - bits)), "clz {ctx}");
            assert_eq!(unary(Op::Ctz, bits, a), u128::from(a.trailing_zeros().min(bits)), "ctz {ctx}");
            assert_eq!(unary(Op::Popcnt, bits, a), u128::from(a.count_ones()), "popcnt {ctx}");
            if bits >= 8 {
                assert_eq!(unary(Op::Bswap, bits, a), a.swap_bytes() >> (128 - bits), "bswap {ctx}");
                let parity = ev(Op::Parity, Sub::NONE, Ty::I1, 0, &[val(bits, a)]).unwrap().low_u64();
                assert_eq!(parity, u64::from((a as u8).count_ones() & 1 == 0), "parity {ctx}");
            }
        }
    }
}

#[test]
fn carry_and_overflow_helpers() {
    for bits in WIDTHS {
        let m = mask(bits);
        for &a in &edges(bits) {
            for &b in &edges(bits) {
                for carry in [0u128, 1] {
                    let ctx = format!("width {bits}, a={a:#x}, b={b:#x}, carry={carry}");
                    let run = |op| {
                        ev(op, Sub::NONE, Ty::I1, 0, &[val(bits, a), val(bits, b), val(1, carry)])
                            .unwrap()
                            .low_u64()
                    };
                    // Exact results in wider arithmetic. For 128 bits, detect with overflowing ops.
                    let (sum, c1) = a.overflowing_add(b);
                    let (sum, c2) = sum.overflowing_add(carry);
                    let carry_out = if bits == 128 { c1 || c2 } else { sum > m };
                    let borrow_out = if bits == 128 {
                        a.checked_sub(b).and_then(|d| d.checked_sub(carry)).is_none()
                    } else {
                        a < b + carry
                    };
                    let (sa, sb) = (sx(a, bits), sx(b, bits));
                    let (min, max) = (sx(1 << (bits - 1), bits), sx(m >> 1, bits));
                    let in_range = |v: Option<i128>| v.is_some_and(|v| (min..=max).contains(&v));
                    let add_overflow =
                        !in_range(sa.checked_add(sb).and_then(|s| s.checked_add(carry as i128)));
                    let sub_overflow =
                        !in_range(sa.checked_sub(sb).and_then(|s| s.checked_sub(carry as i128)));
                    assert_eq!(run(Op::AddCarry), u64::from(carry_out), "addcarry {ctx}");
                    assert_eq!(run(Op::SubBorrow), u64::from(borrow_out), "subborrow {ctx}");
                    // At 128 bits `checked_*` overflow of i128 is exactly signed overflow, except
                    // that an intermediate overflow may cancel: recompute those few cases exactly.
                    let exact_add = if bits == 128 {
                        exact_overflow_128(sa, sb, carry as i128, false)
                    } else {
                        add_overflow
                    };
                    let exact_sub = if bits == 128 {
                        exact_overflow_128(sa, sb, carry as i128, true)
                    } else {
                        sub_overflow
                    };
                    assert_eq!(run(Op::AddOverflow), u64::from(exact_add), "addoverflow {ctx}");
                    assert_eq!(run(Op::SubOverflow), u64::from(exact_sub), "suboverflow {ctx}");
                }
            }
        }
    }
}

/// Signed overflow of `a + b + c` or `a - b - c` at 128 bits, computed on (high, low) halves so
/// that no intermediate overflows.
fn exact_overflow_128(a: i128, b: i128, c: i128, subtract: bool) -> bool {
    // Split into a signed high part and an unsigned low part of 64 bits each: value = hi * 2^64 + lo.
    let split = |v: i128| (v >> 64, v & 0xffff_ffff_ffff_ffff);
    let ((ah, al), (bh, bl)) = (split(a), split(b));
    let (hi, lo) = if subtract { (ah - bh, al - bl - c) } else { (ah + bh, al + bl + c) };
    let hi = hi + (lo >> 64); // carry or borrow out of the low part (arithmetic shift floors)
    !(-(1i128 << 63)..(1i128 << 63)).contains(&hi)
}

#[test]
fn exhaustive_flags_at_8_bits() {
    // Every operand pair and carry at width 8 against plain integer arithmetic.
    for a in 0..=255u64 {
        for b in 0..=255u64 {
            for c in 0..=1u64 {
                let run = |op| eval_small(op, Sub::NONE, Ty::I1, 0, a, b, c, Ty::I8, Ty::I8).unwrap();
                let (sa, sb, sc) = (i64::from(a as u8 as i8), i64::from(b as u8 as i8), c as i64);
                assert_eq!(run(Op::AddCarry), u64::from(a + b + c > 255));
                assert_eq!(run(Op::SubBorrow), u64::from(a < b + c));
                assert_eq!(run(Op::AddOverflow), u64::from(!(-128..=127).contains(&(sa + sb + sc))));
                assert_eq!(run(Op::SubOverflow), u64::from(!(-128..=127).contains(&(sa - sb - sc))));
            }
        }
    }
}

#[test]
fn integer_comparisons() {
    for bits in WIDTHS {
        for &a in &edges(bits) {
            for &b in &edges(bits) {
                let (sa, sb) = (sx(a, bits), sx(b, bits));
                for &cc in IntCC::ALL {
                    let expected = match cc {
                        IntCC::Eq => a == b,
                        IntCC::Ne => a != b,
                        IntCC::Ult => a < b,
                        IntCC::Ule => a <= b,
                        IntCC::Ugt => a > b,
                        IntCC::Uge => a >= b,
                        IntCC::Slt => sa < sb,
                        IntCC::Sle => sa <= sb,
                        IntCC::Sgt => sa > sb,
                        IntCC::Sge => sa >= sb,
                    };
                    let run = |cc: IntCC, x, y| {
                        ev(Op::ICmp, Sub::kind_only(cc as u8), Ty::I1, 0, &[val(bits, x), val(bits, y)])
                            .unwrap()
                            .low_u64()
                            == 1
                    };
                    assert_eq!(run(cc, a, b), expected, "{cc} width {bits}, a={a:#x}, b={b:#x}");
                    assert_eq!(run(cc.inverse(), a, b), !expected);
                    assert_eq!(run(cc.swapped(), b, a), expected);
                }
            }
        }
    }
}

#[test]
fn width_changes() {
    for from in WIDTHS {
        for to in WIDTHS {
            for &a in &edges(from) {
                let ctx = format!("{from} -> {to}, a={a:#x}");
                let run = |op| ev(op, Sub::NONE, ty(to), 0, &[val(from, a)]).unwrap().low_u128();
                let sa = sx(a, from);
                if to > from {
                    assert_eq!(run(Op::ZExt), a, "zext {ctx}");
                    assert_eq!(run(Op::SExt), sa as u128 & mask(to), "sext {ctx}");
                }
                if to < from {
                    assert_eq!(run(Op::Trunc), a & mask(to), "trunc {ctx}");
                    assert_eq!(run(Op::TruncSatU), a.min(mask(to)), "truncsatu {ctx}");
                    let (min, max) = (sx(1 << (to - 1), to), sx(mask(to) >> 1, to));
                    assert_eq!(run(Op::TruncSatS), sa.clamp(min, max) as u128 & mask(to), "truncsats {ctx}");
                    assert_eq!(
                        run(Op::TruncSatSU),
                        sa.clamp(0, mask(to) as i128) as u128,
                        "truncsatsu {ctx}"
                    );
                }
            }
        }
    }
}

#[test]
fn extract_insert_concat_select() {
    for whole in [8u32, 16, 32, 64, 128] {
        for part in [1u32, 8, 16, 32, 64] {
            if part > whole {
                continue;
            }
            for lo in [0, 1, 7, 8, 31, 32, 63, 64, 100].into_iter().filter(|lo| lo + part <= whole) {
                for &a in &edges(whole) {
                    let ctx = format!("whole {whole}, part {part}, lo {lo}, a={a:#x}");
                    let extracted =
                        ev(Op::Extract, Sub::NONE, ty(part), lo, &[val(whole, a)]).unwrap().low_u128();
                    assert_eq!(extracted, (a >> lo) & mask(part), "extract {ctx}");
                    for &p in &edges(part) {
                        let inserted =
                            ev(Op::Insert, Sub::NONE, ty(whole), lo, &[val(whole, a), val(part, p)]).unwrap();
                        assert_eq!(
                            inserted.low_u128(),
                            (a & !(mask(part) << lo)) | (p << lo),
                            "insert {ctx}, p={p:#x}"
                        );
                    }
                }
            }
        }
    }
    for (high, low) in [(1u32, 1u32), (1, 63), (8, 8), (32, 32), (64, 64), (1, 127), (8, 120), (16, 64)] {
        for &a in &edges(high) {
            for &b in &edges(low) {
                let joined =
                    ev(Op::Concat, Sub::NONE, ty(high + low), 0, &[val(high, a), val(low, b)]).unwrap();
                assert_eq!(joined.low_u128(), (a << low) | b, "concat {high}+{low}");
            }
        }
    }
    for bits in WIDTHS {
        let (a, b) = (val(bits, 1), val(bits, 0));
        let pick = |cond| ev(Op::Select, Sub::NONE, ty(bits), 0, &[val(1, cond), a, b]).unwrap();
        assert_eq!(pick(1), a);
        assert_eq!(pick(0), b);
    }
}

// ---- 256 and 512 bits against a bit-serial reference ----

type Bits = Vec<bool>;

fn to_bits(value: &Value) -> Bits {
    (0..value.bits()).map(|i| value.bit(i)).collect()
}

fn from_bits(bits: &Bits) -> Value {
    let mut limbs = [0u64; 8];
    for (i, &bit) in bits.iter().enumerate() {
        limbs[i / 64] |= u64::from(bit) << (i % 64);
    }
    Value::from_limbs(ty(bits.len() as u32), &limbs)
}

fn ref_add(a: &Bits, b: &Bits) -> Bits {
    let mut carry = false;
    a.iter()
        .zip(b)
        .map(|(&x, &y)| {
            let sum = x ^ y ^ carry;
            carry = (x & y) | (carry & (x ^ y));
            sum
        })
        .collect()
}

fn ref_not(a: &Bits) -> Bits {
    a.iter().map(|&x| !x).collect()
}

fn ref_one(len: usize) -> Bits {
    let mut one = vec![false; len];
    one[0] = true;
    one
}

fn ref_sub(a: &Bits, b: &Bits) -> Bits {
    ref_add(&ref_add(a, &ref_not(b)), &ref_one(a.len()))
}

fn ref_shl(a: &Bits, n: usize) -> Bits {
    (0..a.len()).map(|i| i >= n && a[i - n]).collect()
}

fn ref_mul(a: &Bits, b: &Bits) -> Bits {
    let mut acc = vec![false; a.len()];
    for (i, &bit) in b.iter().enumerate() {
        if bit {
            acc = ref_add(&acc, &ref_shl(a, i));
        }
    }
    acc
}

fn ref_less(a: &Bits, b: &Bits) -> bool {
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return b[i];
        }
    }
    false
}

/// Restoring division with one spare bit so the shifted remainder never overflows.
fn ref_divrem(a: &Bits, b: &Bits) -> (Bits, Bits) {
    let n = a.len();
    let mut divisor = b.clone();
    divisor.push(false);
    let mut rem = vec![false; n + 1];
    let mut quotient = vec![false; n];
    for i in (0..n).rev() {
        rem = ref_shl(&rem, 1);
        rem[0] = a[i];
        if !ref_less(&rem, &divisor) {
            rem = ref_sub(&rem, &divisor);
            quotient[i] = true;
        }
    }
    rem.pop();
    (quotient, rem)
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A value with a random number of significant bits, so that small and huge operands mix.
    fn value(&mut self, bits: u32) -> Value {
        let limbs: Vec<u64> = (0..8).map(|_| self.next()).collect();
        let keep = self.next() % u64::from(bits + 1);
        let full = Value::from_limbs(ty(bits), &limbs);
        match self.next() % 4 {
            0 => full,
            1 => full.lshr(bits - keep as u32),
            2 => full.shl(bits - keep as u32),
            _ => Value::ones(ty(bits)).lshr(keep as u32 % bits),
        }
    }
}

#[test]
fn wide_arithmetic_against_bit_serial_reference() {
    let mut rng = Rng(7);
    for bits in [256u32, 512, 200] {
        for round in 0..60 {
            let (a, b) = (rng.value(bits), rng.value(bits));
            let (ra, rb) = (to_bits(&a), to_bits(&b));
            let run = |op| eval(op, Sub::NONE, ty(bits), 0, &[a, b], &[]);
            let ctx = format!("width {bits}, round {round}, a={a}, b={b}");
            assert_eq!(run(Op::Add), Ok(from_bits(&ref_add(&ra, &rb))), "add {ctx}");
            assert_eq!(run(Op::Sub), Ok(from_bits(&ref_sub(&ra, &rb))), "sub {ctx}");
            assert_eq!(run(Op::Mul), Ok(from_bits(&ref_mul(&ra, &rb))), "mul {ctx}");
            if b.is_zero() {
                assert_eq!(run(Op::UDiv), Err(TrapKind::DivideError));
                assert_eq!(run(Op::SRem), Err(TrapKind::DivideError));
            } else {
                let (q, r) = ref_divrem(&ra, &rb);
                assert_eq!(run(Op::UDiv), Ok(from_bits(&q)), "udiv {ctx}");
                assert_eq!(run(Op::URem), Ok(from_bits(&r)), "urem {ctx}");
                // Signed division through magnitudes; MIN / -1 is the only overflow.
                let negate = |x: &Bits| ref_sub(&vec![false; x.len()], x);
                let (na, nb) = (ra[bits as usize - 1], rb[bits as usize - 1]);
                let (q, r) = ref_divrem(
                    &if na { negate(&ra) } else { ra.clone() },
                    &if nb { negate(&rb) } else { rb.clone() },
                );
                if na == nb && q[bits as usize - 1] {
                    assert_eq!(run(Op::SDiv), Err(TrapKind::DivideError), "sdiv overflow {ctx}");
                } else {
                    assert_eq!(
                        run(Op::SDiv),
                        Ok(from_bits(&if na != nb { negate(&q) } else { q })),
                        "sdiv {ctx}"
                    );
                    assert_eq!(run(Op::SRem), Ok(from_bits(&if na { negate(&r) } else { r })), "srem {ctx}");
                }
            }
            let less = ref_less(&ra, &rb);
            let cmp = |cc: IntCC| {
                eval(Op::ICmp, Sub::kind_only(cc as u8), Ty::I1, 0, &[a, b], &[]).unwrap().low_u64() == 1
            };
            assert_eq!(cmp(IntCC::Ult), less, "ult {ctx}");
            assert_eq!(cmp(IntCC::Uge), !less);
            assert_eq!(cmp(IntCC::Eq), ra == rb);
            let signed_less = if a.sign_bit() != b.sign_bit() { a.sign_bit() } else { less };
            assert_eq!(cmp(IntCC::Slt), signed_less, "slt {ctx}");
            assert_eq!(cmp(IntCC::Sge), !signed_less);

            let count = (rng.next() % u64::from(bits + 3)) as u32;
            let shift = |op| {
                eval(op, Sub::NONE, ty(bits), 0, &[a, Value::new(Ty::I16, u64::from(count))], &[]).unwrap()
            };
            assert_eq!(shift(Op::Shl), from_bits(&ref_shl(&ra, count as usize)), "shl {count} {ctx}");
            let lshr: Bits = (0..bits as usize)
                .map(|i| i + (count as usize) < bits as usize && ra[i + count as usize])
                .collect();
            assert_eq!(shift(Op::LShr), from_bits(&lshr), "lshr {count} {ctx}");
            let ashr: Bits =
                (0..bits as usize).map(|i| ra[(i + count as usize).min(bits as usize - 1)]).collect();
            assert_eq!(shift(Op::AShr), from_bits(&ashr), "ashr {count} {ctx}");
            let rol: Bits = (0..bits as usize)
                .map(|i| ra[(i + bits as usize - count as usize % bits as usize) % bits as usize])
                .collect();
            assert_eq!(shift(Op::Rol), from_bits(&rol), "rol {count} {ctx}");
            assert_eq!(
                shift(Op::Ror),
                eval(
                    Op::Rol,
                    Sub::NONE,
                    ty(bits),
                    0,
                    &[a, Value::new(Ty::I16, u64::from(bits - count % bits))],
                    &[]
                )
                .unwrap()
            );

            let ones = ra.iter().filter(|&&bit| bit).count() as u64;
            assert_eq!(eval(Op::Popcnt, Sub::NONE, ty(bits), 0, &[a], &[]).unwrap().low_u64(), ones);
            let leading = ra.iter().rev().take_while(|&&bit| !bit).count() as u64;
            assert_eq!(eval(Op::Clz, Sub::NONE, ty(bits), 0, &[a], &[]).unwrap().low_u64(), leading);
            let trailing = ra.iter().take_while(|&&bit| !bit).count() as u64;
            assert_eq!(eval(Op::Ctz, Sub::NONE, ty(bits), 0, &[a], &[]).unwrap().low_u64(), trailing);
            assert_eq!(eval(Op::Not, Sub::NONE, ty(bits), 0, &[a], &[]).unwrap(), from_bits(&ref_not(&ra)));
            assert_eq!(
                eval(Op::Neg, Sub::NONE, ty(bits), 0, &[a], &[]).unwrap(),
                from_bits(&ref_sub(&vec![false; bits as usize], &ra))
            );
        }
    }
}

#[test]
fn wide_helpers_agree_with_128_bit_results_after_extension() {
    // Ops without a bit-serial reference above: check 256-bit results on zero/sign-extended
    // 128-bit operands against the 128-bit results, which the u128 tests above cover.
    for &a in &edges(128) {
        for &b in &edges(128) {
            let (x, y) = (val(128, a), val(128, b));
            let (zx, zy) = (x.zext(Ty::I256), y.zext(Ty::I256));
            let (sx_, sy) = (x.sext(Ty::I256), y.sext(Ty::I256));
            for op in [Op::UMin, Op::UMax, Op::AddSatU, Op::SubSatU] {
                let narrow = eval(op, Sub::NONE, Ty::I128, 0, &[x, y], &[]).unwrap();
                let wide = eval(op, Sub::NONE, Ty::I256, 0, &[zx, zy], &[]).unwrap();
                if op == Op::AddSatU {
                    // No saturation at 256 bits: the exact sum.
                    assert_eq!(wide, zx.add(&zy));
                } else {
                    assert_eq!(wide, narrow.zext(Ty::I256), "{op:?} a={a:#x} b={b:#x}");
                }
            }
            for op in [Op::SMin, Op::SMax] {
                let narrow = eval(op, Sub::NONE, Ty::I128, 0, &[x, y], &[]).unwrap();
                let wide = eval(op, Sub::NONE, Ty::I256, 0, &[sx_, sy], &[]).unwrap();
                assert_eq!(wide, narrow.sext(Ty::I256), "{op:?} a={a:#x} b={b:#x}");
            }
            // Saturating to 128 bits from an exact 256-bit result.
            let exact_add = sx_.add(&sy);
            let sat = eval(Op::TruncSatS, Sub::NONE, Ty::I128, 0, &[exact_add], &[]).unwrap();
            assert_eq!(sat, eval(Op::AddSatS, Sub::NONE, Ty::I128, 0, &[x, y], &[]).unwrap());
            let exact_sub = sx_.sub(&sy);
            let sat = eval(Op::TruncSatS, Sub::NONE, Ty::I128, 0, &[exact_sub], &[]).unwrap();
            assert_eq!(sat, eval(Op::SubSatS, Sub::NONE, Ty::I128, 0, &[x, y], &[]).unwrap());
            let unsigned_sum = zx.add(&zy);
            let sat = eval(Op::TruncSatU, Sub::NONE, Ty::I128, 0, &[unsigned_sum], &[]).unwrap();
            assert_eq!(sat, eval(Op::AddSatU, Sub::NONE, Ty::I128, 0, &[x, y], &[]).unwrap());
            let sat = eval(Op::TruncSatSU, Sub::NONE, Ty::I128, 0, &[exact_sub], &[]).unwrap();
            let expected =
                if exact_sub.sign_bit() { Value::zero(Ty::I128) } else { exact_sub.trunc(Ty::I128) };
            let fits = exact_sub.sign_bit() || exact_sub.lshr(128).is_zero();
            assert_eq!(sat, if fits { expected } else { Value::ones(Ty::I128) });
            // 256-bit saturating signed add/sub against the exact 512-bit result.
            for (op, exact) in [
                (Op::AddSatS, sx_.sext(Ty::I512).add(&sy.sext(Ty::I512))),
                (Op::SubSatS, sx_.sext(Ty::I512).sub(&sy.sext(Ty::I512))),
            ] {
                let wide = eval(op, Sub::NONE, Ty::I256, 0, &[sx_, sy], &[]).unwrap();
                assert_eq!(wide, eval(Op::TruncSatS, Sub::NONE, Ty::I256, 0, &[exact], &[]).unwrap());
            }
            // 128-bit multiply high through the 256-bit product.
            let product = zx.mul(&zy);
            assert_eq!(
                product.extract(128, Ty::I128),
                eval(Op::MulHiU, Sub::NONE, Ty::I128, 0, &[x, y], &[]).unwrap()
            );
            let product = sx_.mul(&sy);
            assert_eq!(
                product.extract(128, Ty::I128),
                eval(Op::MulHiS, Sub::NONE, Ty::I128, 0, &[x, y], &[]).unwrap()
            );
            // Carry helpers at 256 bits on the extended operands.
            for carry in [0u64, 1] {
                let c = Value::new(Ty::I1, carry);
                let flag = |op, p: &Value, q: &Value| {
                    eval(op, Sub::NONE, Ty::I1, 0, &[*p, *q, c], &[]).unwrap().low_u64() == 1
                };
                assert!(!flag(Op::AddCarry, &zx, &zy));
                assert_eq!(flag(Op::SubBorrow, &zx, &zy), a < b || (a == b && carry == 1));
                assert!(!flag(Op::AddOverflow, &sx_, &sy));
                assert!(!flag(Op::SubOverflow, &sx_, &sy));
                let top = Value::ones(Ty::I256);
                assert_eq!(flag(Op::AddCarry, &top, &zx), a != 0 || carry == 1);
                let max = top.lshr(1);
                assert_eq!(flag(Op::AddOverflow, &max, &zx), a != 0 || carry == 1);
                assert_eq!(flag(Op::SubOverflow, &max.not(), &zx), a != 0 || carry == 1);
            }
        }
    }
}

#[test]
fn wide_field_ops() {
    let mut rng = Rng(11);
    for _ in 0..40 {
        let a = rng.value(512);
        let ra = to_bits(&a);
        for (lo, width) in [(0u32, 512u32), (1, 64), (63, 130), (256, 256), (300, 7), (448, 64), (511, 1)] {
            let part = eval(Op::Extract, Sub::NONE, ty(width), lo, &[a], &[]).unwrap();
            assert_eq!(to_bits(&part), ra[lo as usize..(lo + width) as usize]);
            let filler = rng.value(width);
            let inserted = eval(Op::Insert, Sub::NONE, Ty::I512, lo, &[a, filler], &[]).unwrap();
            let mut expected = ra.clone();
            expected[lo as usize..(lo + width) as usize].copy_from_slice(&to_bits(&filler));
            assert_eq!(to_bits(&inserted), expected);
        }
        let (high, low) = (rng.value(200), rng.value(312));
        let joined = eval(Op::Concat, Sub::NONE, Ty::I512, 0, &[high, low], &[]).unwrap();
        let mut expected = to_bits(&low);
        expected.extend(to_bits(&high));
        assert_eq!(to_bits(&joined), expected);
        let small = rng.value(100);
        assert_eq!(
            eval(Op::ZExt, Sub::NONE, Ty::I512, 0, &[small], &[]).unwrap().lshr(100),
            Value::zero(Ty::I512)
        );
        let extended = eval(Op::SExt, Sub::NONE, Ty::I512, 0, &[small], &[]).unwrap();
        assert!((100..512).all(|i| extended.bit(i) == small.sign_bit()));
        assert_eq!(eval(Op::Trunc, Sub::NONE, ty(100), 0, &[extended], &[]).unwrap(), small);
        let cond = Value::from_bool(rng.next() & 1 == 0);
        let picked = eval(Op::Select, Sub::NONE, Ty::I512, 0, &[cond, a, joined], &[]).unwrap();
        assert_eq!(picked, if cond.bit(0) { a } else { joined });
        assert_eq!(eval(Op::Bswap, Sub::NONE, Ty::I512, 0, &[a], &[]).unwrap().bswap(), a);
        let parity = eval(Op::Parity, Sub::NONE, Ty::I1, 0, &[a], &[]).unwrap().low_u64();
        assert_eq!(parity, u64::from((a.low_u64() as u8).count_ones() & 1 == 0));
    }
}

#[test]
fn non_pure_ops_and_void_are_inert() {
    assert_eq!(eval_small(Op::Store, Sub::NONE, Ty::I64, 0, 1, 2, 3, Ty::I64, Ty::I64), Ok(0));
    assert_eq!(eval(Op::Add, Sub::NONE, Ty::VOID, 0, &[], &[]), Ok(Value::zero(Ty::I1)));
    // Float conversions are not defined above 64 bits; they must stay total.
    let wide = Value::ones(Ty::I128);
    let mode = Sub::kind_only(FToIMode::new(fd_ir::RoundMode::TowardZero, false).raw());
    assert_eq!(eval(Op::FToSI, mode, Ty::I128, 0, &[Value::zero(Ty::I64)], &[]), Ok(Value::zero(Ty::I128)));
    assert_eq!(eval(Op::SIToF, Sub::NONE, Ty::I64, 0, &[wide], &[]), Ok(Value::zero(Ty::I64)));
    let _ = Lane::SCALAR;
}
