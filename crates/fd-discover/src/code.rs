//! The executable address space of an image and the bitmaps discovery keeps over it.
//!
//! Inside this crate a code address is an `u32` RVA (address minus image base). Every per-byte
//! fact (function entry, claimed by a function, instruction start) is one bit in a bitmap indexed
//! by `rva - lo`, where `[lo, hi)` spans the executable ranges.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use fd_image::Image;

/// "No address" in tables of RVAs.
pub(crate) const NONE: u32 = u32::MAX;

/// Executable bytes must lie below `image base + RVA_LIMIT`: the top bit of a stored target tags
/// an import index instead of an address.
pub(crate) const RVA_LIMIT: u64 = 1 << 31;

/// One file-backed executable range.
pub(crate) struct ExecRange<'a> {
    pub rva: u32,
    pub bytes: &'a [u8],
}

impl ExecRange<'_> {
    pub fn end(&self) -> u32 {
        self.rva + self.bytes.len() as u32
    }
}

/// The executable ranges of an image, addressed by RVA.
pub(crate) struct CodeSpace<'a> {
    pub base: u64,
    /// Sorted by address, disjoint, non-empty.
    pub ranges: Vec<ExecRange<'a>>,
    /// Lowest executable RVA and one past the highest.
    pub lo: u32,
    pub hi: u32,
    /// Executable ranges that were left out because they lie beyond [`RVA_LIMIT`].
    pub dropped: usize,
}

impl<'a> CodeSpace<'a> {
    pub fn new(image: &'a Image) -> Self {
        let base = image.image_base();
        let mut ranges = Vec::new();
        let mut dropped = 0;
        for range in image.executable_ranges() {
            let end = range.va.checked_add(range.bytes.len() as u64);
            let fits = range.va >= base && end.is_some_and(|end| end - base <= RVA_LIMIT);
            if !fits || range.bytes.is_empty() {
                dropped += usize::from(!range.bytes.is_empty());
                continue;
            }
            ranges.push(ExecRange { rva: (range.va - base) as u32, bytes: range.bytes });
        }
        ranges.sort_by_key(|r| r.rva);
        let lo = ranges.first().map_or(0, |r| r.rva);
        let hi = ranges.last().map_or(0, |r| r.end());
        CodeSpace { base, ranges, lo, hi, dropped }
    }

    pub fn va(&self, rva: u32) -> u64 {
        self.base + u64::from(rva)
    }

    /// The RVA of `va` when it is below [`RVA_LIMIT`] (executable or not).
    pub fn rva(&self, va: u64) -> Option<u32> {
        let off = va.checked_sub(self.base)?;
        (off < RVA_LIMIT).then_some(off as u32)
    }

    /// Index of the executable range containing `rva`.
    pub fn range_index(&self, rva: u32) -> Option<usize> {
        let after = self.ranges.partition_point(|r| r.rva <= rva);
        let index = after.checked_sub(1)?;
        (rva < self.ranges.get(index)?.end()).then_some(index)
    }

    pub fn is_code(&self, rva: u32) -> bool {
        rva >= self.lo && rva < self.hi && self.range_index(rva).is_some()
    }

    /// The RVA of `va` when it is executable.
    pub fn code_rva(&self, va: u64) -> Option<u32> {
        self.rva(va).filter(|&rva| self.is_code(rva))
    }

    /// The executable bytes from `rva` to the end of its range.
    pub fn bytes_from(&self, rva: u32) -> Option<&'a [u8]> {
        let range = self.ranges.get(self.range_index(rva)?)?;
        range.bytes.get((rva - range.rva) as usize..)
    }

    pub fn total_bytes(&self) -> u64 {
        self.ranges.iter().map(|r| r.bytes.len() as u64).sum()
    }
}

/// A bitmap over the RVA span `[lo, lo + len)`. Addresses outside read as unset.
#[derive(Clone, Default)]
pub(crate) struct Bits {
    lo: u32,
    len: u32,
    words: Vec<u64>,
}

fn low_mask(bits: u32) -> u64 {
    if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 }
}

/// Calls `f(word index, mask)` for every word touched by the bit range `[from, to)`.
fn for_word_masks(from: usize, to: usize, mut f: impl FnMut(usize, u64) -> bool) {
    if from >= to {
        return;
    }
    let (first, last) = (from / 64, (to - 1) / 64);
    for word in first..=last {
        let lo = if word == first { from % 64 } else { 0 } as u32;
        let hi = if word == last { ((to - 1) % 64) as u32 + 1 } else { 64 };
        let mask = low_mask(hi) & !low_mask(lo);
        if !f(word, mask) {
            return;
        }
    }
}

impl Bits {
    pub fn new(space: &CodeSpace<'_>) -> Self {
        let len = space.hi - space.lo;
        Bits { lo: space.lo, len, words: vec![0; (len as usize).div_ceil(64)] }
    }

    fn index(&self, rva: u32) -> Option<usize> {
        let off = rva.checked_sub(self.lo)?;
        (off < self.len).then_some(off as usize)
    }

    /// Clamps an RVA range to bit indices.
    fn clamp(&self, from: u32, to: u32) -> (usize, usize) {
        let from = from.max(self.lo) - self.lo;
        let to = to.clamp(self.lo, self.lo + self.len) - self.lo;
        (from as usize, to as usize)
    }

    pub fn get(&self, rva: u32) -> bool {
        self.index(rva).is_some_and(|i| self.words[i / 64] >> (i % 64) & 1 != 0)
    }

    pub fn set(&mut self, rva: u32) {
        if let Some(i) = self.index(rva) {
            self.words[i / 64] |= 1 << (i % 64);
        }
    }

    pub fn clear(&mut self, rva: u32) {
        if let Some(i) = self.index(rva) {
            self.words[i / 64] &= !(1 << (i % 64));
        }
    }

    pub fn set_range(&mut self, from: u32, to: u32) {
        let (from, to) = self.clamp(from, to);
        for_word_masks(from, to, |word, mask| {
            self.words[word] |= mask;
            true
        });
    }

    /// The lowest set bit in `[from, to)`.
    pub fn next_set(&self, from: u32, to: u32) -> Option<u32> {
        let (from, to) = self.clamp(from, to);
        let mut found = None;
        for_word_masks(from, to, |word, mask| {
            let hit = self.words[word] & mask;
            if hit != 0 {
                found = Some(self.lo + (word * 64) as u32 + hit.trailing_zeros());
            }
            hit == 0
        });
        found
    }

    /// The lowest unset bit in `[from, to)`.
    pub fn next_clear(&self, from: u32, to: u32) -> Option<u32> {
        let (from, to) = self.clamp(from, to);
        let mut found = None;
        for_word_masks(from, to, |word, mask| {
            let hit = !self.words[word] & mask;
            if hit != 0 {
                found = Some(self.lo + (word * 64) as u32 + hit.trailing_zeros());
            }
            hit == 0
        });
        found
    }

    pub fn any(&self, from: u32, to: u32) -> bool {
        self.next_set(from, to).is_some()
    }

    pub fn count(&self) -> u64 {
        self.words.iter().map(|w| u64::from(w.count_ones())).sum()
    }

    pub fn count_range(&self, from: u32, to: u32) -> u64 {
        let (from, to) = self.clamp(from, to);
        let mut n = 0;
        for_word_masks(from, to, |word, mask| {
            n += u64::from((self.words[word] & mask).count_ones());
            true
        });
        n
    }
}

/// A bitmap written by many threads at once. Every write is a `fetch_or` or `fetch_and`, so the
/// final content does not depend on the order of the writers (as long as no bit is set by one
/// and cleared by another in the same phase).
pub(crate) struct AtomicBits {
    lo: u32,
    len: u32,
    words: Vec<AtomicU64>,
    /// Some `claim` found a bit already set.
    overlapped: AtomicBool,
}

impl AtomicBits {
    pub fn new(space: &CodeSpace<'_>) -> Self {
        let len = space.hi - space.lo;
        let words = (0..(len as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        AtomicBits { lo: space.lo, len, words, overlapped: AtomicBool::new(false) }
    }

    fn clamp(&self, from: u32, to: u32) -> (usize, usize) {
        let from = from.max(self.lo) - self.lo;
        let to = to.clamp(self.lo, self.lo + self.len) - self.lo;
        (from as usize, to as usize)
    }

    /// Sets `[from, to)` and records in `twice` every bit that was already set. A bit ends up in
    /// `twice` exactly when two calls covered it, whatever their order.
    pub fn claim(&self, from: u32, to: u32, twice: &AtomicBits) {
        let (from, to) = self.clamp(from, to);
        for_word_masks(from, to, |word, mask| {
            let before = self.words[word].fetch_or(mask, Ordering::Relaxed);
            if before & mask != 0 {
                twice.words[word].fetch_or(before & mask, Ordering::Relaxed);
                twice.overlapped.store(true, Ordering::Relaxed);
            }
            true
        });
    }

    /// Clears `[from, to)`.
    pub fn release(&self, from: u32, to: u32) {
        let (from, to) = self.clamp(from, to);
        for_word_masks(from, to, |word, mask| {
            self.words[word].fetch_and(!mask, Ordering::Relaxed);
            true
        });
    }

    /// Whether any `claim` that named this bitmap as `twice` found an overlap.
    pub fn overlapped(&self) -> bool {
        self.overlapped.load(Ordering::Relaxed)
    }

    /// A snapshot. Call it between parallel phases.
    pub fn to_bits(&self) -> Bits {
        let words = self.words.iter().map(|w| w.load(Ordering::Relaxed)).collect();
        Bits { lo: self.lo, len: self.len, words }
    }
}

const PAGE_SHIFT: u32 = 12;
const PAGE_WORDS: usize = 1 << (PAGE_SHIFT - 6);

/// A sparse bitmap over the RVA span for one worker's current function: pages are allocated on
/// first touch and recycled by [`PagedBits::reset`], so the cost of a function is proportional to
/// the code it touches and the memory to the largest function.
pub(crate) struct PagedBits {
    lo: u32,
    table: Vec<u32>,
    pages: Vec<[u64; PAGE_WORDS]>,
    used: Vec<u32>,
}

impl PagedBits {
    pub fn new(space: &CodeSpace<'_>) -> Self {
        let pages = ((space.hi - space.lo) >> PAGE_SHIFT) as usize + 1;
        PagedBits { lo: space.lo, table: vec![NONE; pages], pages: Vec::new(), used: Vec::new() }
    }

    /// Clears every bit. Linear in the pages touched since the last reset.
    pub fn reset(&mut self) {
        for &page in &self.used {
            let slot = std::mem::replace(&mut self.table[page as usize], NONE);
            self.pages[slot as usize] = [0; PAGE_WORDS];
        }
        self.used.clear();
    }

    fn page(&self, bit: u32) -> Option<&[u64; PAGE_WORDS]> {
        let slot = *self.table.get((bit >> PAGE_SHIFT) as usize)?;
        self.pages.get(slot as usize)
    }

    fn page_mut(&mut self, bit: u32) -> Option<&mut [u64; PAGE_WORDS]> {
        let number = bit >> PAGE_SHIFT;
        let entry = self.table.get_mut(number as usize)?;
        if *entry == NONE {
            *entry = self.used.len() as u32;
            if self.pages.len() < self.used.len() + 1 {
                self.pages.push([0; PAGE_WORDS]);
            }
            self.used.push(number);
        }
        self.pages.get_mut(*entry as usize)
    }

    pub fn get(&self, rva: u32) -> bool {
        let Some(bit) = rva.checked_sub(self.lo) else { return false };
        let in_page = (bit & ((1 << PAGE_SHIFT) - 1)) as usize;
        self.page(bit).is_some_and(|page| page[in_page / 64] >> (in_page % 64) & 1 != 0)
    }

    pub fn set(&mut self, rva: u32) {
        let Some(bit) = rva.checked_sub(self.lo) else { return };
        let in_page = (bit & ((1 << PAGE_SHIFT) - 1)) as usize;
        if let Some(page) = self.page_mut(bit) {
            page[in_page / 64] |= 1 << (in_page % 64);
        }
    }

    pub fn set_range(&mut self, from: u32, to: u32) {
        let (Some(mut bit), Some(end)) = (from.checked_sub(self.lo), to.checked_sub(self.lo)) else { return };
        while bit < end {
            let page_end = ((bit >> PAGE_SHIFT) + 1) << PAGE_SHIFT;
            let stop = end.min(page_end);
            let base = bit & !((1 << PAGE_SHIFT) - 1);
            let Some(page) = self.page_mut(bit) else { return };
            for_word_masks((bit - base) as usize, (stop - base) as usize, |word, mask| {
                page[word] |= mask;
                true
            });
            bit = stop;
        }
    }

    /// The lowest set bit in `[from, to)`.
    pub fn next_set(&self, from: u32, to: u32) -> Option<u32> {
        let (mut bit, end) = (from.checked_sub(self.lo)?, to.checked_sub(self.lo)?);
        while bit < end {
            let page_end = ((bit >> PAGE_SHIFT) + 1) << PAGE_SHIFT;
            let stop = end.min(page_end);
            if let Some(page) = self.page(bit) {
                let base = bit & !((1 << PAGE_SHIFT) - 1);
                let mut found = None;
                for_word_masks((bit - base) as usize, (stop - base) as usize, |word, mask| {
                    let hit = page[word] & mask;
                    if hit != 0 {
                        found = Some(self.lo + base + (word * 64) as u32 + hit.trailing_zeros());
                    }
                    hit == 0
                });
                if found.is_some() {
                    return found;
                }
            }
            bit = stop;
        }
        None
    }
}

/// Multiplicative hashing for `u32` keys (addresses). Only lookups depend on it, never an
/// iteration order.
#[derive(Default)]
pub(crate) struct AddrHasher(u64);

impl Hasher for AddrHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }

    fn write_u32(&mut self, value: u32) {
        let mixed = (u64::from(value) ^ self.0).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ (mixed >> 29);
    }
}

pub(crate) type AddrMap<V> = HashMap<u32, V, BuildHasherDefault<AddrHasher>>;
pub(crate) type AddrSet = std::collections::HashSet<u32, BuildHasherDefault<AddrHasher>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(lo: u32, len: u32) -> Bits {
        Bits { lo, len, words: vec![0; (len as usize).div_ceil(64)] }
    }

    #[test]
    fn bit_ranges() {
        let mut b = bits(0x1000, 300);
        assert!(!b.get(0x1000) && !b.get(0x0fff) && !b.get(0x2000));
        b.set(0x1005);
        b.set_range(0x103e, 0x1083);
        assert!(b.get(0x1005) && b.get(0x103e) && b.get(0x1082) && !b.get(0x1083) && !b.get(0x103d));
        assert_eq!(b.count(), 1 + 0x45);
        assert_eq!(b.next_set(0x1000, 0x2000), Some(0x1005));
        assert_eq!(b.next_set(0x1006, 0x103e), None);
        assert_eq!(b.next_set(0x1006, 0x2000), Some(0x103e));
        assert_eq!(b.next_clear(0x103e, 0x2000), Some(0x1083));
        assert_eq!(b.next_clear(0x1040, 0x1080), None);
        assert_eq!(b.count_range(0x1000, 0x1040), 3);
        assert!(b.any(0, 0x1006) && !b.any(0x1100, u32::MAX));
        b.clear(0x1005);
        assert!(!b.get(0x1005));
        b.set(0x5000); // out of range: ignored
        b.set_range(0x112b, 0x9000); // clamped
        assert!(b.get(0x112b) && b.count_range(0, u32::MAX) == 0x45 + 1);
    }

    #[test]
    fn claims_record_overlaps_only() {
        let space = CodeSpace { base: 0, ranges: Vec::new(), lo: 0x100, hi: 0x400, dropped: 0 };
        let (claimed, twice) = (AtomicBits::new(&space), AtomicBits::new(&space));
        claimed.claim(0x100, 0x180, &twice);
        claimed.claim(0x200, 0x210, &twice);
        assert!(!twice.overlapped());
        claimed.claim(0x170, 0x205, &twice);
        assert!(twice.overlapped());
        let (released, twice) = (claimed.to_bits(), twice.to_bits());
        claimed.release(0x178, 0x202);
        let after = claimed.to_bits();
        assert!(after.get(0x177) && !after.get(0x178) && !after.get(0x201) && after.get(0x202));
        let claimed = released;
        assert_eq!(claimed.count(), 0x110);
        assert_eq!(twice.count(), 0x10 + 5);
        assert!(twice.get(0x170) && twice.get(0x17f) && !twice.get(0x180) && twice.get(0x204));
    }

    #[test]
    fn paged_bits_reset_and_scan() {
        let space = CodeSpace { base: 0, ranges: Vec::new(), lo: 0x1000, hi: 0x90_0000, dropped: 0 };
        let mut p = PagedBits::new(&space);
        assert!(!p.get(0x1234));
        p.set(0x1234);
        p.set_range(0x1ff0, 0x3010);
        p.set(0x80_0000);
        assert!(p.get(0x1234) && p.get(0x1ff0) && p.get(0x2800) && p.get(0x300f) && !p.get(0x3010));
        assert_eq!(p.next_set(0x1000, 0x1234), None);
        assert_eq!(p.next_set(0x1000, 0x1235), Some(0x1234));
        assert_eq!(p.next_set(0x1235, 0x90_0000), Some(0x1ff0));
        assert_eq!(p.next_set(0x3010, 0x90_0000), Some(0x80_0000));
        assert_eq!(p.used.len(), 4);
        p.reset();
        assert!(!p.get(0x1234) && !p.get(0x2800) && p.next_set(0x1000, 0x90_0000).is_none());
        p.set(0x2800);
        assert!(p.get(0x2800) && !p.get(0x2801) && p.pages.len() == 4);
        p.set(0x0fff); // below the span: ignored
        p.set(0xa0_0000); // above: ignored
        assert!(!p.get(0xa0_0000));
    }
}
