//! The address map: sorted, non-overlapping mappings and the byte reads built on them.
//!
//! Loaders use it while they parse (every table address in a PE or in an ELF dynamic segment is a
//! virtual address) and [`Image`](crate::Image) uses the same code afterwards, so a table is found
//! at load time exactly where a consumer would later read it.

use crate::types::{Bytes, Mapping, Perm};

#[derive(Default)]
pub(crate) struct AddrMap {
    maps: Vec<Mapping>,
}

/// What [`AddrMap::build`] had to repair.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct MapRepairs {
    /// Mappings dropped because they were empty or wrapped around the address space.
    pub invalid: u32,
    /// Mappings clipped or dropped because a mapping at a lower address already covered them.
    pub overlapping: u32,
    /// Address of the first overlap.
    pub first_overlap: u64,
}

impl AddrMap {
    /// Sorts the mappings by address and makes them disjoint.
    ///
    /// Where two mappings overlap, the one that starts lower keeps the shared range (table order
    /// breaks ties) and the other is clipped to what remains after it. A native loader would
    /// either reject such a file or let the later mapping win; neither is knowable here, so the
    /// rule only has to be deterministic.
    pub(crate) fn build(mut raw: Vec<Mapping>) -> (AddrMap, MapRepairs) {
        let mut repairs = MapRepairs::default();
        let before = raw.len();
        raw.retain(|m| m.mem_size > 0 && m.va.checked_add(m.mem_size).is_some());
        repairs.invalid = (before - raw.len()) as u32;
        raw.sort_by_key(|m| m.va);

        let mut maps: Vec<Mapping> = Vec::with_capacity(raw.len());
        let mut end = 0u64;
        for mut m in raw {
            m.file_size = m.file_size.min(m.mem_size);
            if !maps.is_empty() && m.va < end {
                if repairs.overlapping == 0 {
                    repairs.first_overlap = m.va;
                }
                repairs.overlapping += 1;
                let cut = end - m.va;
                if cut >= m.mem_size {
                    continue;
                }
                m.va += cut;
                m.mem_size -= cut;
                if cut < m.file_size {
                    m.file_off = m.file_off.saturating_add(cut);
                    m.file_size -= cut;
                } else {
                    m.file_size = 0;
                }
            }
            end = m.va + m.mem_size;
            maps.push(m);
        }
        (AddrMap { maps }, repairs)
    }

    pub(crate) fn mappings(&self) -> &[Mapping] {
        &self.maps
    }

    fn index_of(&self, va: u64) -> Option<usize> {
        let i = self.maps.partition_point(|m| m.va <= va).checked_sub(1)?;
        self.maps.get(i).filter(|m| m.contains(va)).map(|_| i)
    }

    pub(crate) fn find(&self, va: u64) -> Option<&Mapping> {
        self.index_of(va).and_then(|i| self.maps.get(i))
    }

    pub(crate) fn perm(&self, va: u64) -> Perm {
        self.find(va).map_or(Perm::NONE, |m| m.perm)
    }

    pub(crate) fn is_executable(&self, va: u64) -> bool {
        self.perm(va).executable()
    }

    /// File offset of a file-backed address.
    pub(crate) fn file_offset(&self, va: u64) -> Option<u64> {
        let m = self.find(va)?;
        let off = va - m.va;
        if off < m.file_size { m.file_off.checked_add(off) } else { None }
    }

    /// Reads `len` bytes at `va`.
    ///
    /// The range must lie in one mapping, with one exception: it may continue into following
    /// mappings that extend both the address range and the file range without a gap (the pieces
    /// of a segment that was split by permissions).
    pub(crate) fn bytes<'a>(&self, data: &'a [u8], va: u64, len: u64) -> Bytes<'a> {
        let Some(mut i) = self.index_of(va) else { return Bytes::Unmapped };
        let Some(first) = self.maps.get(i) else { return Bytes::Unmapped };
        let off = va - first.va;
        if off >= first.file_size {
            return if len <= first.mem_size - off { Bytes::ZeroFill } else { Bytes::Unmapped };
        }
        let Some(start) = first.file_off.checked_add(off) else { return Bytes::Truncated };
        let mut run = first.file_size - off;
        let mut last = first;
        while run < len && last.file_size == last.mem_size {
            let Some(next) = self.maps.get(i + 1) else { break };
            let contiguous = next.va == last.end()
                && last.file_off.checked_add(last.file_size) == Some(next.file_off)
                && next.file_size > 0;
            if !contiguous {
                break;
            }
            run += next.file_size;
            last = next;
            i += 1;
        }
        if run >= len {
            return match crate::read::slice(data, start, len) {
                Some(bytes) => Bytes::Mapped(bytes),
                None => Bytes::Truncated,
            };
        }
        if len - run > last.mem_size - last.file_size {
            return Bytes::Unmapped;
        }
        match crate::read::slice(data, start, run) {
            Some(bytes) => Bytes::MappedThenZero(bytes),
            None => Bytes::Truncated,
        }
    }

    /// `len` file-backed bytes at `va`, or `None` for anything else.
    pub(crate) fn slice<'a>(&self, data: &'a [u8], va: u64, len: u64) -> Option<&'a [u8]> {
        match self.bytes(data, va, len) {
            Bytes::Mapped(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// The file-backed bytes from `va` to the end of the file-backed part of its mapping, clamped
    /// to the end of the file. `None` when `va` is not file-backed or the file ends before it.
    pub(crate) fn tail<'a>(&self, data: &'a [u8], va: u64) -> Option<&'a [u8]> {
        let m = self.find(va)?;
        let off = va - m.va;
        if off >= m.file_size {
            return None;
        }
        let start = usize::try_from(m.file_off.checked_add(off)?).ok()?;
        let rest = data.get(start..)?;
        let want = usize::try_from(m.file_size - off).unwrap_or(usize::MAX);
        Some(rest.get(..want).unwrap_or(rest)).filter(|bytes| !bytes.is_empty())
    }

    /// Reads `N` bytes; zero-fill reads as zeros.
    pub(crate) fn read<const N: usize>(&self, data: &[u8], va: u64) -> Option<[u8; N]> {
        match self.bytes(data, va, N as u64) {
            Bytes::Mapped(bytes) => bytes.try_into().ok(),
            Bytes::ZeroFill => Some([0; N]),
            Bytes::MappedThenZero(bytes) => {
                let mut out = [0u8; N];
                out.get_mut(..bytes.len())?.copy_from_slice(bytes);
                Some(out)
            }
            Bytes::Unmapped | Bytes::Truncated => None,
        }
    }

    pub(crate) fn u32(&self, data: &[u8], va: u64) -> Option<u32> {
        self.read(data, va).map(u32::from_le_bytes)
    }

    pub(crate) fn u64(&self, data: &[u8], va: u64) -> Option<u64> {
        self.read(data, va).map(u64::from_le_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(va: u64, mem: u64, off: u64, file: u64) -> Mapping {
        Mapping { va, mem_size: mem, file_off: off, file_size: file, perm: Perm::R }
    }

    fn data() -> Vec<u8> {
        (0..=255u8).collect()
    }

    #[test]
    fn distinguishes_mapped_zero_fill_unmapped_and_truncated() {
        let (map, repairs) = AddrMap::build(vec![m(0x1000, 0x20, 0x10, 0x10), m(0x3000, 0x100, 0xf0, 0x100)]);
        assert_eq!(repairs, MapRepairs::default());
        let d = data();
        assert_eq!(map.bytes(&d, 0x1000, 4), Bytes::Mapped(&[0x10, 0x11, 0x12, 0x13]));
        assert_eq!(map.bytes(&d, 0x100e, 4), Bytes::MappedThenZero(&[0x1e, 0x1f]));
        assert_eq!(map.bytes(&d, 0x1010, 0x10), Bytes::ZeroFill);
        assert_eq!(map.bytes(&d, 0x1010, 0x11), Bytes::Unmapped);
        assert_eq!(map.bytes(&d, 0x101f, 2), Bytes::Unmapped);
        assert_eq!(map.bytes(&d, 0x0fff, 1), Bytes::Unmapped);
        assert_eq!(map.bytes(&d, 0x2000, 1), Bytes::Unmapped);
        // The second mapping claims 0x100 file bytes at 0xf0 but the file ends at 0x100.
        assert_eq!(map.bytes(&d, 0x3000, 0x10), Bytes::Mapped(&d[0xf0..]));
        assert_eq!(map.bytes(&d, 0x3000, 0x11), Bytes::Truncated);
        assert_eq!(map.bytes(&d, 0x3010, 1), Bytes::Truncated);
        assert_eq!(map.tail(&d, 0x3008).map(<[u8]>::len), Some(8));
        assert_eq!(map.tail(&d, 0x3010), None, "mapped, but the file has ended");
        assert_eq!(map.tail(&d, 0x1010), None);
    }

    #[test]
    fn integer_reads_cover_zero_fill() {
        let (map, _) = AddrMap::build(vec![m(0x1000, 0x20, 0x10, 0x10)]);
        let d = data();
        assert_eq!(map.u32(&d, 0x1000), Some(0x1312_1110));
        assert_eq!(map.u32(&d, 0x100e), Some(0x0000_1f1e));
        assert_eq!(map.u64(&d, 0x1010), Some(0));
        assert_eq!(map.u64(&d, 0x101c), None);
        assert_eq!(map.file_offset(0x100f), Some(0x1f));
        assert_eq!(map.file_offset(0x1010), None);
    }

    #[test]
    fn reads_continue_across_file_contiguous_mappings() {
        let (map, _) =
            AddrMap::build(vec![m(0x1000, 8, 0x10, 8), m(0x1008, 8, 0x18, 8), m(0x1010, 8, 0x80, 8)]);
        let d = data();
        assert_eq!(map.bytes(&d, 0x1004, 8), Bytes::Mapped(&d[0x14..0x1c]));
        // The third mapping continues the addresses but not the file.
        assert_eq!(map.bytes(&d, 0x100c, 8), Bytes::Unmapped);
    }

    #[test]
    fn overlaps_are_clipped_lowest_address_first() {
        let raw = vec![
            m(0x2000, 0x100, 0x40, 0x100),
            m(0x1000, 0x1080, 0, 0x80),
            m(0x1800, 0x10, 0, 0x10),
            m(0, 0, 0, 0),
            m(u64::MAX - 1, 4, 0, 0),
        ];
        let (map, repairs) = AddrMap::build(raw);
        assert_eq!(repairs, MapRepairs { invalid: 2, overlapping: 2, first_overlap: 0x1800 });
        assert_eq!(
            map.mappings(),
            &[m(0x1000, 0x1080, 0, 0x80), m(0x2080, 0x80, 0xc0, 0x80)],
            "the mapping inside another is dropped, the straddling one keeps its tail"
        );
    }

    #[test]
    fn unsorted_input_is_sorted() {
        let (map, repairs) = AddrMap::build(vec![m(0x3000, 1, 0, 1), m(0x1000, 1, 0, 1), m(0x2000, 1, 0, 1)]);
        assert_eq!(repairs, MapRepairs::default());
        assert_eq!(map.mappings().iter().map(|m| m.va).collect::<Vec<_>>(), [0x1000, 0x2000, 0x3000]);
        assert!(map.find(0x2000).is_some());
        assert!(map.find(0x2001).is_none());
    }
}
