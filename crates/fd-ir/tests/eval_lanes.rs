//! Lane-wise evaluation and `Shuffle`: against per-lane scalar evaluation (which the scalar tests
//! cover) and against hand-computed results of the x86 instructions they model.

use fd_ir::{FToIMode, FloatCC, IntCC, Lane, MinMaxKind, Op, RoundMode, Sub, TrapKind, Ty, Value, eval};

fn ty(bits: u32) -> Ty {
    Ty::new(bits).unwrap()
}

fn v128(value: u128) -> Value {
    Value::from_u128(Ty::I128, value)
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

    /// A vector whose lanes are often edge values (0, all ones, sign bit) so that saturation,
    /// comparisons and signed corner cases are hit.
    fn vector(&mut self, bits: u32, lane: u32) -> Value {
        let lane_ty = ty(lane);
        let mut out = Value::zero(ty(bits));
        for i in 0..bits / lane {
            let random = Value::from_limbs(lane_ty, &[self.next(), self.next(), self.next(), self.next()]);
            let lane_value = match self.next() % 8 {
                0 => Value::zero(lane_ty),
                1 => Value::ones(lane_ty),
                2 => Value::new(lane_ty, 1).shl(lane - 1),
                3 => Value::ones(lane_ty).lshr(1),
                4 => Value::new(lane_ty, self.next() % 4),
                _ => random,
            };
            out = out.insert(i * lane, &lane_value);
        }
        out
    }
}

/// Lane-wise result assembled from scalar evaluations.
fn by_lanes(op: Op, kind: u8, bits: u32, lane: u32, args: &[Value]) -> Result<Value, TrapKind> {
    let mut out = Value::zero(ty(bits));
    for i in 0..bits / lane {
        let lanes: Vec<Value> = args.iter().map(|a| a.extract(i * lane, ty(lane))).collect();
        out = out.insert(i * lane, &eval(op, Sub::kind_only(kind), ty(lane), 0, &lanes, &[])?);
    }
    Ok(out)
}

#[test]
fn same_width_ops_equal_scalar_evaluation_per_lane() {
    let binary = [
        Op::Add,
        Op::Sub,
        Op::Mul,
        Op::MulHiU,
        Op::MulHiS,
        Op::And,
        Op::Or,
        Op::Xor,
        Op::UMin,
        Op::UMax,
        Op::SMin,
        Op::SMax,
        Op::AddSatU,
        Op::AddSatS,
        Op::SubSatU,
        Op::SubSatS,
        Op::Shl,
        Op::LShr,
        Op::AShr,
        Op::Rol,
        Op::Ror,
    ];
    let unary = [Op::Not, Op::Neg, Op::Clz, Op::Ctz, Op::Popcnt, Op::Bswap];
    let mut rng = Rng(3);
    for (bits, lane) in [
        (128, 8),
        (128, 16),
        (128, 32),
        (128, 64),
        (256, 8),
        (256, 32),
        (256, 128),
        (512, 64),
        (512, 128),
        (512, 256),
        (64, 8),
        (64, 32),
    ] {
        let sub = Sub::lane_only(Lane::from_bits(lane).unwrap());
        for _ in 0..12 {
            let (a, b) = (rng.vector(bits, lane), rng.vector(bits, lane));
            for op in binary {
                let got = eval(op, sub, ty(bits), 0, &[a, b], &[]);
                assert_eq!(got, by_lanes(op, 0, bits, lane, &[a, b]), "{op:?} {bits}/{lane} {a} {b}");
            }
            for op in unary {
                let got = eval(op, sub, ty(bits), 0, &[a], &[]);
                assert_eq!(got, by_lanes(op, 0, bits, lane, &[a]), "{op:?} {bits}/{lane} {a}");
            }
        }
    }
}

#[test]
fn comparisons_produce_lane_masks() {
    let mut rng = Rng(5);
    for (bits, lane) in [(128, 8), (128, 32), (256, 64), (512, 128)] {
        let lane_sub = Lane::from_bits(lane).unwrap();
        for _ in 0..10 {
            let (a, b) = (rng.vector(bits, lane), rng.vector(bits, lane));
            for &cc in IntCC::ALL {
                let got = eval(Op::ICmp, Sub::new(cc as u8, lane_sub), ty(bits), 0, &[a, b], &[]).unwrap();
                for i in 0..bits / lane {
                    let (x, y) = (a.extract(i * lane, ty(lane)), b.extract(i * lane, ty(lane)));
                    let bit =
                        eval(Op::ICmp, Sub::kind_only(cc as u8), Ty::I1, 0, &[x, y], &[]).unwrap().bit(0);
                    let expected = if bit { Value::ones(ty(lane)) } else { Value::zero(ty(lane)) };
                    assert_eq!(got.extract(i * lane, ty(lane)), expected, "{cc} {bits}/{lane} lane {i}");
                }
            }
        }
    }
    // PCMPEQD xmm, xmm.
    let a = v128(0x0000_0001_ffff_ffff_0000_0003_0000_0004);
    let b = v128(0x0000_0001_0000_0000_0000_0003_0000_0005);
    let eq = eval(Op::ICmp, Sub::new(IntCC::Eq as u8, Lane::X32), Ty::I128, 0, &[a, b], &[]).unwrap();
    assert_eq!(eq, v128(0xffff_ffff_0000_0000_ffff_ffff_0000_0000));
    // PCMPGTB: signed bytes.
    let gt = eval(
        Op::ICmp,
        Sub::new(IntCC::Sgt as u8, Lane::X8),
        Ty::I16,
        0,
        &[Value::new(Ty::I16, 0x7f01), Value::new(Ty::I16, 0x80ff)],
        &[],
    );
    assert_eq!(gt.unwrap().low_u64(), 0xffff);
}

#[test]
fn float_lanes() {
    let lanes32 = |values: [f32; 4]| {
        let mut out = Value::zero(Ty::I128);
        for (i, value) in values.iter().enumerate() {
            out.set_bits(i as u32 * 32, 32, value.to_bits().into());
        }
        out
    };
    let lanes64 = |values: [f64; 2]| {
        let mut out = Value::zero(Ty::I128);
        for (i, value) in values.iter().enumerate() {
            out.set_bits(i as u32 * 64, 64, value.to_bits());
        }
        out
    };
    let x32 = Sub::lane_only(Lane::X32);
    let a = lanes32([1.5, -2.0, f32::INFINITY, 0.0]);
    let b = lanes32([2.25, 4.0, f32::INFINITY, -0.0]);
    // ADDPS / MULPS / SQRTPS.
    assert_eq!(eval(Op::FAdd, x32, Ty::I128, 0, &[a, b], &[]), Ok(lanes32([3.75, 2.0, f32::INFINITY, 0.0])));
    assert_eq!(
        eval(Op::FMul, x32, Ty::I128, 0, &[a, b], &[]),
        Ok(lanes32([3.375, -8.0, f32::INFINITY, -0.0]))
    );
    let roots = eval(Op::FSqrt, x32, Ty::I128, 0, &[b], &[]).unwrap();
    assert_eq!(roots, lanes32([1.5, 2.0, f32::INFINITY, -0.0]));
    // inf - inf in one lane: the default NaN there, the others unaffected.
    let diff = eval(Op::FSub, x32, Ty::I128, 0, &[a, b], &[]).unwrap();
    assert_eq!(diff.get_bits(64, 32), 0xffc0_0000);
    assert_eq!(diff.get_bits(0, 32), u64::from((-0.75f32).to_bits()));
    // CMPLTPS and MINPS/MAXPS.
    let lt = eval(Op::FCmp, Sub::new(FloatCC::Olt as u8, Lane::X32), Ty::I128, 0, &[a, b], &[]).unwrap();
    assert_eq!(lt, v128(0x0000_0000_0000_0000_ffff_ffff_ffff_ffff));
    let min = eval(Op::FMin, Sub::new(MinMaxKind::X86 as u8, Lane::X32), Ty::I128, 0, &[a, b], &[]).unwrap();
    assert_eq!(min, lanes32([1.5, -2.0, f32::INFINITY, -0.0]));
    // ADDPD, ROUNDPD (toward zero), FMA on doubles.
    let x64 = Sub::lane_only(Lane::X64);
    let (c, d) = (lanes64([1.75, -1e308]), lanes64([0.25, -1e308]));
    assert_eq!(eval(Op::FAdd, x64, Ty::I128, 0, &[c, d], &[]), Ok(lanes64([2.0, f64::NEG_INFINITY])));
    let rounded = eval(Op::FRound, Sub::new(RoundMode::TowardZero as u8, Lane::X64), Ty::I128, 0, &[c], &[]);
    assert_eq!(rounded, Ok(lanes64([1.0, -1e308])));
    let fma = eval(
        Op::FMulAdd,
        x64,
        Ty::I128,
        0,
        &[lanes64([2.0, 3.0]), lanes64([4.0, 5.0]), lanes64([1.0, -1.0])],
        &[],
    );
    assert_eq!(fma, Ok(lanes64([9.0, 14.0])));

    // CVTDQ2PS, CVTTPS2DQ (with the integer indefinite), CVTPS2PD, CVTPD2PS, CVTPD2DQ.
    let ints = v128(0xffff_ffff_0000_0002_8000_0000_7fff_ffff);
    let converted = eval(Op::SIToF, x32, Ty::I128, 0, &[ints], &[]).unwrap();
    assert_eq!(converted, lanes32([2_147_483_648.0, -2_147_483_648.0, 2.0, -1.0]));
    let rtz = FToIMode::new(RoundMode::TowardZero, false).raw();
    let floats = lanes32([-1.9, 3e9, f32::NAN, 7.99]);
    let truncated = eval(Op::FToSI, Sub::new(rtz, Lane::X32), Ty::I128, 0, &[floats], &[]).unwrap();
    assert_eq!(truncated, v128(0x0000_0007_8000_0000_8000_0000_ffff_ffff));
    let low_half = Value::new(Ty::I64, (u64::from(2.5f32.to_bits()) << 32) | u64::from((-1.0f32).to_bits()));
    assert_eq!(eval(Op::FConvert, x64, Ty::I128, 0, &[low_half], &[]), Ok(lanes64([-1.0, 2.5])));
    let narrowed = eval(Op::FConvert, x32, Ty::I64, 0, &[lanes64([0.1, 1e300])], &[]).unwrap();
    assert_eq!(narrowed.low_u64(), u64::from(f32::INFINITY.to_bits()) << 32 | u64::from(0.1f32.to_bits()));
    let rne = FToIMode::new(RoundMode::NearestEven, false).raw();
    let to_ints =
        eval(Op::FToSI, Sub::new(rne, Lane::X32), Ty::I64, 0, &[lanes64([2.5, -3.5])], &[]).unwrap();
    assert_eq!(to_ints.low_u64(), 0xffff_fffc_0000_0002);
    let unsigned = eval(Op::UIToF, x64, Ty::I128, 0, &[Value::new(Ty::I64, 0xffff_ffff_0000_0003)], &[]);
    assert_eq!(unsigned, Ok(lanes64([3.0, 4_294_967_295.0])));
}

#[test]
fn widening_and_narrowing_lanes() {
    // PMOVZXBD / PMOVSXBD: four bytes to four dwords.
    let bytes = Value::new(Ty::I32, 0x80_7f_01_ff);
    let zext = eval(Op::ZExt, Sub::lane_only(Lane::X32), Ty::I128, 0, &[bytes], &[]).unwrap();
    assert_eq!(zext, v128(0x0000_0080_0000_007f_0000_0001_0000_00ff));
    let sext = eval(Op::SExt, Sub::lane_only(Lane::X32), Ty::I128, 0, &[bytes], &[]).unwrap();
    assert_eq!(sext, v128(0xffff_ff80_0000_007f_0000_0001_ffff_ffff));
    // PACKSSWB / PACKUSWB on eight words -> eight bytes.
    let words = v128(0x7fff_8000_00ff_0100_ff80_ff7f_0080_007f);
    let packss = eval(Op::TruncSatS, Sub::lane_only(Lane::X8), Ty::I64, 0, &[words], &[]).unwrap();
    assert_eq!(packss.low_u64(), 0x7f_80_7f_7f_80_80_7f_7f);
    let packus = eval(Op::TruncSatSU, Sub::lane_only(Lane::X8), Ty::I64, 0, &[words], &[]).unwrap();
    assert_eq!(packus.low_u64(), 0xff_00_ff_ff_00_00_80_7f);
    let truncated = eval(Op::Trunc, Sub::lane_only(Lane::X8), Ty::I64, 0, &[words], &[]).unwrap();
    assert_eq!(truncated.low_u64(), 0xff_00_ff_00_80_7f_80_7f);
    let unsigned = eval(Op::TruncSatU, Sub::lane_only(Lane::X8), Ty::I64, 0, &[words], &[]).unwrap();
    assert_eq!(unsigned.low_u64(), 0xff_ff_ff_ff_ff_ff_80_7f);
    // 256 -> 128 bits with 128-bit source lanes halves... a 2 x 128 -> 2 x 64 truncation.
    let wide = Value::ones(Ty::I256).insert(0, &Value::from_u128(Ty::I128, 5));
    let halves = eval(Op::Trunc, Sub::lane_only(Lane::X64), Ty::I128, 0, &[wide], &[]).unwrap();
    assert_eq!(halves, v128((u128::from(u64::MAX) << 64) | 5));
}

#[test]
fn shifts_with_shared_and_per_lane_counts() {
    let a = v128(0x8000_0001_0000_00ff_ffff_ffff_0000_0010);
    let x32 = Sub::lane_only(Lane::X32);
    // PSLLD xmm, 4 / PSRAD xmm, 4: one count for all lanes (a count that is not vector-typed).
    let count = Value::new(Ty::I64, 4);
    assert_eq!(
        eval(Op::Shl, x32, Ty::I128, 0, &[a, count], &[]),
        Ok(v128(0x0000_0010_0000_0ff0_ffff_fff0_0000_0100))
    );
    assert_eq!(
        eval(Op::AShr, x32, Ty::I128, 0, &[a, count], &[]),
        Ok(v128(0xf800_0000_0000_000f_ffff_ffff_0000_0001))
    );
    // A count of the lane width or more clears (or sign-fills) every lane, as PSLLD/PSRAD do.
    let big = Value::new(Ty::I64, 32);
    assert_eq!(eval(Op::LShr, x32, Ty::I128, 0, &[a, big], &[]), Ok(v128(0)));
    assert_eq!(
        eval(Op::AShr, x32, Ty::I128, 0, &[a, big], &[]),
        Ok(v128(0xffff_ffff_0000_0000_ffff_ffff_0000_0000))
    );
    let huge = Value::from_u128(Ty::I128, 1 << 100).zext(Ty::I256);
    let wide = Value::ones(Ty::I512);
    assert_eq!(
        eval(Op::Shl, Sub::lane_only(Lane::X64), Ty::I512, 0, &[wide, huge], &[]),
        Ok(Value::zero(Ty::I512))
    );
    // VPSLLVD: per-lane counts (the count has the vector's type).
    let counts = v128(0x0000_0020_0000_0008_0000_0001_0000_0000);
    assert_eq!(
        eval(Op::Shl, x32, Ty::I128, 0, &[a, counts], &[]),
        Ok(v128(0x0000_0000_0000_ff00_ffff_fffe_0000_0010))
    );
}

#[test]
fn lane_wise_select_uses_the_mask_sign_bit() {
    // BLENDVPS: the top bit of each mask lane selects.
    let mask = v128(0x8000_0000_7fff_ffff_ffff_ffff_0000_0000);
    let (a, b) =
        (v128(0x1111_1111_2222_2222_3333_3333_4444_4444), v128(0xaaaa_aaaa_bbbb_bbbb_cccc_cccc_dddd_dddd));
    let blended = eval(Op::Select, Sub::lane_only(Lane::X32), Ty::I128, 0, &[mask, a, b], &[]).unwrap();
    assert_eq!(blended, v128(0x1111_1111_bbbb_bbbb_3333_3333_dddd_dddd));
    // PBLENDVB granularity, and 128-bit lanes of a 256-bit vector.
    let bytes = eval(
        Op::Select,
        Sub::lane_only(Lane::X8),
        Ty::I16,
        0,
        &[Value::new(Ty::I16, 0x80_7f), Value::new(Ty::I16, 0x1122), Value::new(Ty::I16, 0x3344)],
        &[],
    );
    assert_eq!(bytes.unwrap().low_u64(), 0x1144);
    let mask = Value::new(Ty::I256, 0).insert(255, &Value::from_bool(true));
    let (x, y) = (Value::ones(Ty::I256), Value::zero(Ty::I256));
    let picked = eval(Op::Select, Sub::lane_only(Lane::X128), Ty::I256, 0, &[mask, x, y], &[]).unwrap();
    assert_eq!(picked, Value::ones(Ty::I128).zext(Ty::I256).shl(128));
}

#[test]
fn shuffles() {
    let a = v128(0x0000_0003_0000_0002_0000_0001_0000_0000);
    let b = v128(0x0000_0007_0000_0006_0000_0005_0000_0004);
    let x32 = Sub::lane_only(Lane::X32);
    let run = |table: &[u8]| eval(Op::Shuffle, x32, Ty::I128, 0, &[a, b], table).unwrap();
    // PSHUFD xmm, a, 0x1b reverses the lanes.
    assert_eq!(run(&[3, 2, 1, 0]), v128(0x0000_0000_0000_0001_0000_0002_0000_0003));
    // UNPCKLPS interleaves the low halves; UNPCKHPS the high halves.
    assert_eq!(run(&[0, 4, 1, 5]), v128(0x0000_0005_0000_0001_0000_0004_0000_0000));
    assert_eq!(run(&[2, 6, 3, 7]), v128(0x0000_0007_0000_0003_0000_0006_0000_0002));
    // SHUFPS: two lanes from each operand; a broadcast; zeroed lanes (INSERTPS zero mask, PSLLDQ).
    assert_eq!(run(&[1, 0, 7, 6]), v128(0x0000_0006_0000_0007_0000_0000_0000_0001));
    assert_eq!(run(&[5, 5, 5, 5]), v128(0x0000_0005_0000_0005_0000_0005_0000_0005));
    assert_eq!(run(&[0xff, 0xff, 0, 1]), v128(0x0000_0001_0000_0000_0000_0000_0000_0000));
    // PSRLDQ by 3 bytes as a byte shuffle; PALIGNR-style concatenation across operands.
    let bytes = v128(0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100);
    let table: Vec<u8> = (0..16).map(|i| if i + 3 < 16 { i + 3 } else { 0xff }).collect();
    let shifted = eval(Op::Shuffle, Sub::lane_only(Lane::X8), Ty::I128, 0, &[bytes, bytes], &table).unwrap();
    assert_eq!(shifted, v128(0x0000_000f_0e0d_0c0b_0a09_0807_0605_0403));
    let table: Vec<u8> = (0..16).map(|i| i + 12).collect();
    let aligned = eval(Op::Shuffle, Sub::lane_only(Lane::X8), Ty::I128, 0, &[bytes, bytes], &table).unwrap();
    assert_eq!(aligned, v128(0x0b0a_0908_0706_0504_0302_0100_0f0e_0d0c));
    // 128-bit lanes of 256-bit vectors (VPERM2I128), and a missing table entry reads as zero.
    let low = Value::from_u128(Ty::I128, 1).zext(Ty::I256);
    let high = Value::from_u128(Ty::I128, 2).zext(Ty::I256).shl(128);
    let swapped =
        eval(Op::Shuffle, Sub::lane_only(Lane::X128), Ty::I256, 0, &[low.or(&high), low], &[1, 2]).unwrap();
    assert_eq!(swapped, Value::from_u128(Ty::I128, 2).zext(Ty::I256).or(&low.shl(128)));
    assert_eq!(eval(Op::Shuffle, x32, Ty::I128, 0, &[a, b], &[1]).unwrap(), v128(1));
}
