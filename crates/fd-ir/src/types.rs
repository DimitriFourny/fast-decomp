//! Value types (bit widths) and the lane width of lane-wise operations.

use core::fmt;

/// The type of a value: its width in bits, 1 to 512. `Ty::VOID` (width 0) is the type of an
/// instruction that produces no value. There is no signedness and no float type: operations carry
/// the interpretation.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Ty(u16);

impl Ty {
    pub const MAX_BITS: u32 = 512;
    pub const VOID: Ty = Ty(0);
    pub const I1: Ty = Ty(1);
    pub const I8: Ty = Ty(8);
    pub const I16: Ty = Ty(16);
    pub const I32: Ty = Ty(32);
    pub const I64: Ty = Ty(64);
    pub const I128: Ty = Ty(128);
    pub const I256: Ty = Ty(256);
    pub const I512: Ty = Ty(512);

    /// The type of `bits` bits; `None` unless `1 <= bits <= 512`.
    #[inline]
    pub const fn new(bits: u32) -> Option<Ty> {
        if bits >= 1 && bits <= Self::MAX_BITS { Some(Ty(bits as u16)) } else { None }
    }

    /// Like [`new`](Self::new) for a width known to be valid. Panics otherwise.
    #[inline]
    pub const fn bits_of(bits: u32) -> Ty {
        match Self::new(bits) {
            Some(ty) => ty,
            None => panic!("type width out of range"),
        }
    }

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0 as u32
    }

    #[inline]
    pub const fn is_void(self) -> bool {
        self.0 == 0
    }

    /// Width in bytes when the width is a whole number of bytes.
    #[inline]
    pub const fn bytes(self) -> Option<u32> {
        if self.0 != 0 && self.0.is_multiple_of(8) { Some(self.0 as u32 / 8) } else { None }
    }

    /// 32 or 64: a width float operations accept.
    #[inline]
    pub const fn is_float(self) -> bool {
        self.0 == 32 || self.0 == 64
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Debug for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_void() { write!(f, "void") } else { write!(f, "i{}", self.0) }
    }
}

/// The lane width of a lane-wise instruction, or [`Lane::SCALAR`] for an ordinary one.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Lane(u8);

impl Lane {
    pub const SCALAR: Lane = Lane(0);
    pub const X8: Lane = Lane(1);
    pub const X16: Lane = Lane(2);
    pub const X32: Lane = Lane(3);
    pub const X64: Lane = Lane(4);
    pub const X128: Lane = Lane(5);
    pub const X256: Lane = Lane(6);

    /// The lane of `bits` bits (8, 16, 32, 64, 128 or 256).
    pub const fn from_bits(bits: u32) -> Option<Lane> {
        match bits {
            8 => Some(Lane::X8),
            16 => Some(Lane::X16),
            32 => Some(Lane::X32),
            64 => Some(Lane::X64),
            128 => Some(Lane::X128),
            256 => Some(Lane::X256),
            _ => None,
        }
    }

    /// Lane width in bits; 0 for [`Lane::SCALAR`].
    #[inline]
    pub const fn bits(self) -> u32 {
        if self.0 == 0 { 0 } else { 4 << self.0 }
    }

    #[inline]
    pub const fn is_scalar(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub(crate) const fn code(self) -> u8 {
        self.0
    }

    #[inline]
    pub(crate) const fn from_code(code: u8) -> Lane {
        Lane(code)
    }
}

impl fmt::Debug for Lane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_scalar() { write!(f, "scalar") } else { write!(f, "x{}", self.bits()) }
    }
}

/// The second opcode byte of an instruction: a sub-kind (comparison predicate, rounding mode, trap
/// kind, ...; 0 when the op has none) and the lane width.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Sub(u8);

impl Sub {
    /// No sub-kind, scalar.
    pub const NONE: Sub = Sub(0);
    const KIND_MASK: u8 = 0x1f;

    /// A sub-kind with no lane. `kind` must be below 32.
    #[inline]
    pub const fn kind_only(kind: u8) -> Sub {
        debug_assert!(kind <= Self::KIND_MASK);
        Sub(kind)
    }

    #[inline]
    pub const fn new(kind: u8, lane: Lane) -> Sub {
        debug_assert!(kind <= Self::KIND_MASK);
        Sub(kind | lane.code() << 5)
    }

    #[inline]
    pub const fn lane_only(lane: Lane) -> Sub {
        Sub(lane.code() << 5)
    }

    #[inline]
    pub const fn kind(self) -> u8 {
        self.0 & Self::KIND_MASK
    }

    #[inline]
    pub const fn lane(self) -> Lane {
        Lane::from_code(self.0 >> 5)
    }

    #[inline]
    pub const fn with_lane(self, lane: Lane) -> Sub {
        Sub::new(self.kind(), lane)
    }

    #[inline]
    pub const fn raw(self) -> u8 {
        self.0
    }
}

impl fmt::Debug for Sub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sub({}, {:?})", self.kind(), self.lane())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ty_range() {
        assert_eq!(Ty::new(0), None);
        assert_eq!(Ty::new(513), None);
        assert_eq!(Ty::new(512), Some(Ty::I512));
        assert_eq!(Ty::new(7).unwrap().bytes(), None);
        assert_eq!(Ty::I128.bytes(), Some(16));
        assert_eq!(Ty::VOID.bytes(), None);
        assert!(Ty::VOID.is_void() && !Ty::I1.is_void());
        assert!(Ty::I32.is_float() && Ty::I64.is_float() && !Ty::I16.is_float());
        assert_eq!(format!("{} {:?} {:?}", Ty::I64, Ty::I8, Ty::VOID), "64 i8 void");
    }

    #[test]
    fn lanes_and_sub() {
        for bits in [8, 16, 32, 64, 128, 256] {
            assert_eq!(Lane::from_bits(bits).unwrap().bits(), bits);
        }
        assert_eq!(Lane::from_bits(24), None);
        assert_eq!(Lane::SCALAR.bits(), 0);
        let sub = Sub::new(13, Lane::X32);
        assert_eq!((sub.kind(), sub.lane()), (13, Lane::X32));
        assert_eq!(Sub::kind_only(31).with_lane(Lane::X256).kind(), 31);
        assert_eq!(Sub::lane_only(Lane::X8).lane().bits(), 8);
        assert_eq!(Sub::NONE.lane(), Lane::SCALAR);
    }
}
