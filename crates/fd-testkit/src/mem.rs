//! The memory image of a test: page-aligned regions at fixed addresses.

use std::fmt;

pub const PAGE_SIZE: u64 = 4096;

/// Lowest address a region may use (the usual `vm.mmap_min_addr`).
pub const USER_MIN: u64 = 0x1_0000;
/// One past the highest address a region may use: the end of the 47-bit user address space.
pub const USER_MAX: u64 = 0x7FFF_FFFF_F000;
/// The one page of the user address space the native runner keeps for itself (it holds the
/// `syscall` instruction the runner uses to map regions). Readable and executable in the child;
/// regions may not overlap it.
pub const HARNESS_PAGE: u64 = 0x6000_0000_0000;

/// Access rights of a region. On x86-64 a writable or executable page is always readable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Perm {
    R,
    Rw,
    Rx,
    Rwx,
}

impl Perm {
    pub fn writable(self) -> bool {
        matches!(self, Perm::Rw | Perm::Rwx)
    }

    pub fn executable(self) -> bool {
        matches!(self, Perm::Rx | Perm::Rwx)
    }
}

/// A contiguous mapped range. `addr` and `data.len()` are multiples of [`PAGE_SIZE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub addr: u64,
    pub perm: Perm,
    pub data: Vec<u8>,
}

impl Region {
    pub fn end(&self) -> u64 {
        self.addr + self.data.len() as u64
    }
}

/// Why a region was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapError {
    /// Address or length is not a non-zero multiple of the page size.
    Unaligned {
        addr: u64,
        len: u64,
    },
    /// Outside `USER_MIN..USER_MAX`, or overlapping [`HARNESS_PAGE`].
    OutOfRange {
        addr: u64,
        len: u64,
    },
    Overlap {
        addr: u64,
        len: u64,
    },
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MapError::Unaligned { addr, len } => {
                write!(f, "region {addr:#x}+{len:#x} is not a non-empty whole number of pages")
            }
            MapError::OutOfRange { addr, len } => {
                write!(f, "region {addr:#x}+{len:#x} is outside the usable address range")
            }
            MapError::Overlap { addr, len } => write!(f, "region {addr:#x}+{len:#x} overlaps another region"),
        }
    }
}

impl std::error::Error for MapError {}

/// One byte that an execution changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemChange {
    pub addr: u64,
    pub old: u8,
    pub new: u8,
}

/// A set of non-overlapping regions, kept sorted by address. Everything else is unmapped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    regions: Vec<Region>,
}

impl Memory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a zero-filled region.
    pub fn map(&mut self, addr: u64, len: u64, perm: Perm) -> Result<(), MapError> {
        if len == 0 || !addr.is_multiple_of(PAGE_SIZE) || !len.is_multiple_of(PAGE_SIZE) {
            return Err(MapError::Unaligned { addr, len });
        }
        let end = addr.checked_add(len).filter(|&end| addr >= USER_MIN && end <= USER_MAX);
        let Some(end) = end else { return Err(MapError::OutOfRange { addr, len }) };
        if addr < HARNESS_PAGE + PAGE_SIZE && end > HARNESS_PAGE {
            return Err(MapError::OutOfRange { addr, len });
        }
        let at = self.regions.partition_point(|r| r.addr < addr);
        let overlaps_prev = at > 0 && self.regions[at - 1].end() > addr;
        let overlaps_next = at < self.regions.len() && self.regions[at].addr < end;
        if overlaps_prev || overlaps_next {
            return Err(MapError::Overlap { addr, len });
        }
        self.regions.insert(at, Region { addr, perm, data: vec![0; len as usize] });
        Ok(())
    }

    /// The regions, sorted by address.
    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn region_index(&self, addr: u64) -> Option<usize> {
        let at = self.regions.partition_point(|r| r.addr <= addr);
        (at > 0 && addr < self.regions[at - 1].end()).then(|| at - 1)
    }

    /// The region containing `addr`.
    pub fn region_at(&self, addr: u64) -> Option<&Region> {
        self.region_index(addr).map(|i| &self.regions[i])
    }

    /// The bytes `addr..addr+len`, if they all lie inside one region (permissions are not checked).
    pub fn read(&self, addr: u64, len: usize) -> Option<&[u8]> {
        let r = self.region_at(addr)?;
        let start = (addr - r.addr) as usize;
        r.data.get(start..start.checked_add(len)?)
    }

    /// Mutable view of `addr..addr+len`, if inside one region (permissions are not checked: this
    /// is how a test prepares read-only and code regions too).
    pub fn slice_mut(&mut self, addr: u64, len: usize) -> Option<&mut [u8]> {
        let i = self.region_index(addr)?;
        let r = &mut self.regions[i];
        let start = (addr - r.addr) as usize;
        r.data.get_mut(start..start.checked_add(len)?)
    }

    /// Copies `bytes` to `addr`. Returns false (and writes nothing) if the range is not inside one
    /// region.
    #[must_use]
    pub fn write(&mut self, addr: u64, bytes: &[u8]) -> bool {
        match self.slice_mut(addr, bytes.len()) {
            Some(dst) => {
                dst.copy_from_slice(bytes);
                true
            }
            None => false,
        }
    }

    pub fn read_u64(&self, addr: u64) -> Option<u64> {
        self.read(addr, 8).map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }

    /// Applies the changes an execution reported, giving the memory after it. Changes outside the
    /// regions are ignored (the runner never reports any).
    pub fn apply(&mut self, changes: &[MemChange]) {
        for c in changes {
            if let Some(b) = self.slice_mut(c.addr, 1) {
                b[0] = c.new;
            }
        }
    }

    /// The bytes at which `after` differs from `self`, in address order. Both images must have the
    /// same regions; bytes of regions missing from `after` are not reported.
    pub fn changes_to(&self, after: &Memory) -> Vec<MemChange> {
        let mut out = Vec::new();
        for r in &self.regions {
            if let Some(new) = after.read(r.addr, r.data.len()) {
                diff_bytes(r.addr, &r.data, new, &mut out);
            }
        }
        out
    }
}

/// Appends the differing bytes of two equally long slices.
pub(crate) fn diff_bytes(base: u64, old: &[u8], new: &[u8], out: &mut Vec<MemChange>) {
    const CHUNK: usize = 256;
    for (i, (a, b)) in old.chunks(CHUNK).zip(new.chunks(CHUNK)).enumerate() {
        if a == b {
            continue;
        }
        let chunk_base = base + (i * CHUNK) as u64;
        for (j, (&x, &y)) in a.iter().zip(b).enumerate() {
            if x != y {
                out.push(MemChange { addr: chunk_base + j as u64, old: x, new: y });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_validates_alignment_range_and_overlap() {
        let mut m = Memory::new();
        assert_eq!(
            m.map(0x10_0001, 0x1000, Perm::Rw),
            Err(MapError::Unaligned { addr: 0x10_0001, len: 0x1000 })
        );
        assert_eq!(
            m.map(0x10_0000, 0x800, Perm::Rw),
            Err(MapError::Unaligned { addr: 0x10_0000, len: 0x800 })
        );
        assert_eq!(m.map(0x10_0000, 0, Perm::Rw), Err(MapError::Unaligned { addr: 0x10_0000, len: 0 }));
        assert!(matches!(m.map(0, 0x1000, Perm::Rw), Err(MapError::OutOfRange { .. })));
        assert!(matches!(m.map(USER_MAX, 0x1000, Perm::Rw), Err(MapError::OutOfRange { .. })));
        assert!(matches!(m.map(!0xFFF, 0x2000, Perm::Rw), Err(MapError::OutOfRange { .. })));
        assert!(matches!(m.map(HARNESS_PAGE - 0x1000, 0x2000, Perm::R), Err(MapError::OutOfRange { .. })));
        m.map(0x20_0000, 0x2000, Perm::Rw).unwrap();
        m.map(0x10_0000, 0x1000, Perm::Rx).unwrap();
        m.map(USER_MAX - 0x1000, 0x1000, Perm::R).unwrap();
        m.map(HARNESS_PAGE + 0x1000, 0x1000, Perm::R).unwrap();
        assert!(matches!(m.map(0x20_1000, 0x1000, Perm::Rw), Err(MapError::Overlap { .. })));
        assert!(matches!(m.map(0x1F_F000, 0x2000, Perm::Rw), Err(MapError::Overlap { .. })));
        let addrs: Vec<u64> = m.regions().iter().map(|r| r.addr).collect();
        assert_eq!(addrs, [0x10_0000, 0x20_0000, HARNESS_PAGE + 0x1000, USER_MAX - 0x1000]);
    }

    #[test]
    fn reads_and_writes_stay_inside_one_region() {
        let mut m = Memory::new();
        m.map(0x20_0000, 0x1000, Perm::Rw).unwrap();
        m.map(0x20_1000, 0x1000, Perm::R).unwrap();
        assert!(m.write(0x20_0FF8, &7u64.to_le_bytes()));
        assert_eq!(m.read_u64(0x20_0FF8), Some(7));
        assert!(!m.write(0x20_0FFC, &[0; 8]), "crossing into the next region is refused");
        assert_eq!(m.read(0x20_2000, 1), None);
        assert_eq!(m.read(0x1F_FFFF, 1), None);
        assert_eq!(m.region_at(0x20_1FFF).map(|r| r.perm), Some(Perm::R));
    }

    #[test]
    fn changes_round_trip_through_apply() {
        let mut before = Memory::new();
        before.map(0x20_0000, 0x2000, Perm::Rw).unwrap();
        let mut after = before.clone();
        assert!(after.write(0x20_00FE, &[1, 2, 3, 4]));
        assert!(after.write(0x20_1FFF, &[9]));
        let changes = before.changes_to(&after);
        let addrs: Vec<u64> = changes.iter().map(|c| c.addr).collect();
        assert_eq!(addrs, [0x20_00FE, 0x20_00FF, 0x20_0100, 0x20_0101, 0x20_1FFF]);
        assert_eq!(changes[4], MemChange { addr: 0x20_1FFF, old: 0, new: 9 });
        before.apply(&changes);
        assert_eq!(before, after);
    }
}
