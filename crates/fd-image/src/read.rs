//! Bounds-checked little-endian readers over file bytes.
//!
//! Two layers. The `Option`-returning functions take an offset that comes from the file and never
//! panic. The `leNN` functions read a field at a constant offset inside a record whose length the
//! caller has already fixed (a `chunks_exact` item, a slice returned by [`slice`]); their index is a
//! constant of this crate, never file data.

use std::slice::ChunksExact;

#[inline]
fn array<const N: usize>(d: &[u8], off: u64) -> Option<[u8; N]> {
    let o = usize::try_from(off).ok()?;
    d.get(o..o.checked_add(N)?)?.try_into().ok()
}

#[inline]
pub(crate) fn u16(d: &[u8], off: u64) -> Option<u16> {
    array(d, off).map(u16::from_le_bytes)
}

#[inline]
pub(crate) fn u32(d: &[u8], off: u64) -> Option<u32> {
    array(d, off).map(u32::from_le_bytes)
}

#[inline]
pub(crate) fn u64(d: &[u8], off: u64) -> Option<u64> {
    array(d, off).map(u64::from_le_bytes)
}

#[inline]
pub(crate) fn u32_be(d: &[u8], off: u64) -> Option<u32> {
    array(d, off).map(u32::from_be_bytes)
}

#[inline]
pub(crate) fn u64_be(d: &[u8], off: u64) -> Option<u64> {
    array(d, off).map(u64::from_be_bytes)
}

/// `d[off..off + len]`, or `None` when any part of it is outside `d`.
#[inline]
pub(crate) fn slice(d: &[u8], off: u64, len: u64) -> Option<&[u8]> {
    let o = usize::try_from(off).ok()?;
    let l = usize::try_from(len).ok()?;
    d.get(o..o.checked_add(l)?)
}

/// `d[off..]`, or `None` when `off` is past the end.
#[inline]
pub(crate) fn tail(d: &[u8], off: u64) -> Option<&[u8]> {
    d.get(usize::try_from(off).ok()?..)
}

/// The bytes of a table of `count` records of `size` bytes at `off`, clamped to the whole records
/// the file really holds. The flag is true when the table had to be clamped.
pub(crate) fn table(d: &[u8], off: u64, count: u64, size: usize) -> (&[u8], bool) {
    let avail = tail(d, off).unwrap_or(&[]);
    let want = usize::try_from(count).ok().and_then(|c| c.checked_mul(size));
    match want.and_then(|w| avail.get(..w)) {
        Some(table) => (table, false),
        None => (avail.get(..avail.len() - avail.len() % size.max(1)).unwrap_or(&[]), true),
    }
}

/// [`table`] as an iterator over its records.
pub(crate) fn records(d: &[u8], off: u64, count: u64, size: usize) -> (ChunksExact<'_, u8>, bool) {
    let (table, clamped) = table(d, off, count, size);
    (table.chunks_exact(size), clamped)
}

#[inline]
pub(crate) fn le16(rec: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([rec[o], rec[o + 1]])
}

#[inline]
pub(crate) fn le32(rec: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([rec[o], rec[o + 1], rec[o + 2], rec[o + 3]])
}

#[inline]
pub(crate) fn le64(rec: &[u8], o: usize) -> u64 {
    (le32(rec, o) as u64) | ((le32(rec, o + 4) as u64) << 32)
}

/// Length of the NUL-terminated string at the start of `d`, or `None` when no NUL follows.
#[inline]
pub(crate) fn cstr_len(d: &[u8]) -> Option<usize> {
    std::ffi::CStr::from_bytes_until_nul(d).ok().map(|s| s.to_bytes().len())
}

/// A forward cursor for the variable-length encodings (LEB128 streams, DWARF pointers).
#[derive(Clone)]
pub(crate) struct Cursor<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(d: &'a [u8]) -> Self {
        Cursor { d, pos: 0 }
    }

    pub(crate) fn at(d: &'a [u8], pos: usize) -> Self {
        Cursor { d, pos }
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn skip(&mut self, n: u64) -> Option<()> {
        let end = self.pos.checked_add(usize::try_from(n).ok()?)?;
        if end > self.d.len() {
            return None;
        }
        self.pos = end;
        Some(())
    }

    pub(crate) fn u8(&mut self) -> Option<u8> {
        let v = *self.d.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }

    pub(crate) fn u16(&mut self) -> Option<u16> {
        let v = u16(self.d, self.pos as u64)?;
        self.pos += 2;
        Some(v)
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        let v = u32(self.d, self.pos as u64)?;
        self.pos += 4;
        Some(v)
    }

    pub(crate) fn u64(&mut self) -> Option<u64> {
        let v = u64(self.d, self.pos as u64)?;
        self.pos += 8;
        Some(v)
    }

    /// Unsigned LEB128. Bits beyond 64 are dropped, as the native tools do.
    pub(crate) fn uleb(&mut self) -> Option<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.u8()?;
            if shift < 64 {
                value |= u64::from(byte & 0x7f) << shift;
            }
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
        }
    }

    /// Signed LEB128.
    pub(crate) fn sleb(&mut self) -> Option<i64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.u8()?;
            if shift < 64 {
                value |= u64::from(byte & 0x7f) << shift;
            }
            shift += 7;
            if byte & 0x80 == 0 {
                if shift < 64 && byte & 0x40 != 0 {
                    value |= u64::MAX << shift;
                }
                return Some(value as i64);
            }
        }
    }

    /// The NUL-terminated string at the cursor, without its terminator; the cursor moves past it.
    pub(crate) fn cstr(&mut self) -> Option<&'a [u8]> {
        let rest = self.d.get(self.pos..)?;
        let len = cstr_len(rest)?;
        self.pos += len + 1;
        rest.get(..len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_width_reads_are_bounds_checked() {
        let d = [1u8, 2, 3, 4, 5, 6, 7, 8, 9];
        assert_eq!(u16(&d, 0), Some(0x0201));
        assert_eq!(u32(&d, 5), Some(0x0908_0706));
        assert_eq!(u32(&d, 6), None);
        assert_eq!(u64(&d, 1), Some(0x0908_0706_0504_0302));
        assert_eq!(u64(&d, 2), None);
        assert_eq!(u64(&d, u64::MAX), None);
        assert_eq!(u32_be(&d, 0), Some(0x0102_0304));
        assert_eq!(slice(&d, 8, 1), Some(&d[8..]));
        assert_eq!(slice(&d, 8, 2), None);
        assert_eq!(slice(&d, u64::MAX, u64::MAX), None);
        assert_eq!(tail(&d, 9), Some(&d[9..]));
        assert_eq!(tail(&d, 10), None);
    }

    #[test]
    fn records_clamp_to_the_file() {
        let d = [0u8; 10];
        let (it, clamped) = records(&d, 2, 2, 4);
        assert_eq!((it.len(), clamped), (2, false));
        let (it, clamped) = records(&d, 2, u64::MAX, 4);
        assert_eq!((it.len(), clamped), (2, true));
        let (it, clamped) = records(&d, 11, 1, 4);
        assert_eq!((it.len(), clamped), (0, true));
    }

    #[test]
    fn leb128() {
        let mut c = Cursor::new(&[0xe5, 0x8e, 0x26, 0x7f, 0x80, 0x7f, 0x80]);
        assert_eq!(c.uleb(), Some(624_485));
        assert_eq!(c.sleb(), Some(-1));
        assert_eq!(c.sleb(), Some(-128));
        assert_eq!(c.uleb(), None);
        // An over-long encoding must not overflow the shift.
        let long = [0xffu8; 12];
        let mut bytes = long.to_vec();
        bytes.push(0x01);
        assert_eq!(Cursor::new(&bytes).uleb(), Some(u64::MAX));
        assert_eq!(Cursor::new(&bytes).sleb(), Some(-1));
    }

    #[test]
    fn cstr_stops_at_nul() {
        let mut c = Cursor::new(b"ab\0cd");
        assert_eq!(c.cstr(), Some(&b"ab"[..]));
        assert_eq!(c.pos(), 3);
        assert_eq!(c.cstr(), None);
    }
}
