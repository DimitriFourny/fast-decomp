//! Virtual and image-relative addresses.

use core::fmt;

/// A virtual address in the analysed image's address space.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Va(pub u64);

/// An address relative to the image base (PE style). Images are smaller than 4 GiB.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Rva(pub u32);

impl Va {
    #[inline]
    pub const fn new(value: u64) -> Self {
        Va(value)
    }

    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// `self + offset`, or `None` on overflow of the 64-bit address space.
    #[inline]
    pub const fn checked_add(self, offset: u64) -> Option<Va> {
        match self.0.checked_add(offset) {
            Some(v) => Some(Va(v)),
            None => None,
        }
    }

    #[inline]
    pub const fn checked_sub(self, offset: u64) -> Option<Va> {
        match self.0.checked_sub(offset) {
            Some(v) => Some(Va(v)),
            None => None,
        }
    }

    /// `self + offset` for a signed displacement (branch targets, RIP-relative operands).
    #[inline]
    pub const fn checked_add_signed(self, offset: i64) -> Option<Va> {
        match self.0.checked_add_signed(offset) {
            Some(v) => Some(Va(v)),
            None => None,
        }
    }

    /// `self + offset` modulo 2^64. Machine address arithmetic wraps; use this only where the
    /// machine's own behaviour is being modelled.
    #[inline]
    pub const fn wrapping_add(self, offset: u64) -> Va {
        Va(self.0.wrapping_add(offset))
    }

    /// `self - base` when `self >= base`.
    #[inline]
    pub const fn checked_offset_from(self, base: Va) -> Option<u64> {
        self.0.checked_sub(base.0)
    }

    /// The image-relative address of `self` for an image loaded at `image_base`, when it fits.
    #[inline]
    pub fn checked_rva(self, image_base: Va) -> Option<Rva> {
        let offset = self.0.checked_sub(image_base.0)?;
        u32::try_from(offset).ok().map(Rva)
    }
}

impl Rva {
    #[inline]
    pub const fn new(value: u32) -> Self {
        Rva(value)
    }

    #[inline]
    pub const fn get(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn checked_add(self, offset: u32) -> Option<Rva> {
        match self.0.checked_add(offset) {
            Some(v) => Some(Rva(v)),
            None => None,
        }
    }

    #[inline]
    pub const fn checked_sub(self, offset: u32) -> Option<Rva> {
        match self.0.checked_sub(offset) {
            Some(v) => Some(Rva(v)),
            None => None,
        }
    }

    /// `self - base` when `self >= base`.
    #[inline]
    pub const fn checked_offset_from(self, base: Rva) -> Option<u32> {
        self.0.checked_sub(base.0)
    }

    /// The virtual address of `self` in an image loaded at `image_base`.
    #[inline]
    pub const fn to_va(self, image_base: Va) -> Option<Va> {
        image_base.checked_add(self.0 as u64)
    }
}

macro_rules! hex_fmt {
    ($t:ty) => {
        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:#x}", self.0)
            }
        }
        impl fmt::Debug for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:#x}", self.0)
            }
        }
        impl fmt::LowerHex for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::LowerHex::fmt(&self.0, f)
            }
        }
    };
}
hex_fmt!(Va);
hex_fmt!(Rva);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn va_arithmetic_is_checked() {
        let a = Va(0x1000);
        assert_eq!(a.checked_add(0x10), Some(Va(0x1010)));
        assert_eq!(Va(u64::MAX).checked_add(1), None);
        assert_eq!(a.checked_sub(0x1001), None);
        assert_eq!(a.checked_add_signed(-0x1000), Some(Va(0)));
        assert_eq!(a.checked_add_signed(-0x1001), None);
        assert_eq!(Va(u64::MAX).wrapping_add(2), Va(1));
        assert_eq!(Va(0x1234).checked_offset_from(a), Some(0x234));
        assert_eq!(a.checked_offset_from(Va(0x1234)), None);
    }

    #[test]
    fn rva_conversions() {
        let base = Va(0x1_4000_0000);
        assert_eq!(Va(0x1_4000_1000).checked_rva(base), Some(Rva(0x1000)));
        assert_eq!(Va(0x1000).checked_rva(base), None);
        assert_eq!(Va(0x2_4000_0000).checked_rva(base), None);
        assert_eq!(Rva(0x1000).to_va(base), Some(Va(0x1_4000_1000)));
        assert_eq!(Rva(1).to_va(Va(u64::MAX)), None);
        assert_eq!(Rva(u32::MAX).checked_add(1), None);
        assert_eq!(Rva(8).checked_sub(9), None);
        assert_eq!(Rva(8).checked_offset_from(Rva(3)), Some(5));
    }

    #[test]
    fn formatting_is_hex() {
        assert_eq!(format!("{}", Va(0x401000)), "0x401000");
        assert_eq!(format!("{:?}", Rva(0x10)), "0x10");
        assert_eq!(format!("{:x}", Va(0xabc)), "abc");
    }
}
