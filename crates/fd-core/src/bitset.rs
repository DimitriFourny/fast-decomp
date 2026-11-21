//! Bitsets: a growable one keyed by an id type, and a fixed-size `Copy` one.

use core::fmt;
use core::marker::PhantomData;

use crate::Idx;

/// A growable set of ids, one bit per id. `clear()` keeps the allocation.
#[derive(Clone)]
pub struct BitSet<I: Idx = usize> {
    words: Vec<u64>,
    marker: PhantomData<fn(I)>,
}

impl<I: Idx> BitSet<I> {
    pub const fn new() -> Self {
        BitSet { words: Vec::new(), marker: PhantomData }
    }

    /// An empty set with room for ids below `len` without reallocation.
    pub fn with_len(len: usize) -> Self {
        BitSet { words: vec![0; len.div_ceil(64)], marker: PhantomData }
    }

    /// Empties the set and makes room for ids below `len`.
    pub fn reset(&mut self, len: usize) {
        self.words.clear();
        self.words.resize(len.div_ceil(64), 0);
    }

    /// Empties the set.
    pub fn clear(&mut self) {
        self.words.fill(0);
    }

    /// Adds `id`; returns `true` when it was not present.
    #[inline]
    pub fn insert(&mut self, id: I) -> bool {
        let (word, mask) = split(id.index());
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let old = self.words[word];
        self.words[word] = old | mask;
        old & mask == 0
    }

    /// Removes `id`; returns `true` when it was present.
    #[inline]
    pub fn remove(&mut self, id: I) -> bool {
        let (word, mask) = split(id.index());
        match self.words.get_mut(word) {
            Some(w) => {
                let old = *w;
                *w = old & !mask;
                old & mask != 0
            }
            None => false,
        }
    }

    #[inline]
    pub fn contains(&self, id: I) -> bool {
        let (word, mask) = split(id.index());
        self.words.get(word).is_some_and(|w| w & mask != 0)
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    pub fn count(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// `self |= other`; returns `true` when `self` changed.
    pub fn union_with(&mut self, other: &BitSet<I>) -> bool {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        let mut changed = false;
        for (a, &b) in self.words.iter_mut().zip(&other.words) {
            let new = *a | b;
            changed |= new != *a;
            *a = new;
        }
        changed
    }

    /// `self &= other`; returns `true` when `self` changed.
    pub fn intersect_with(&mut self, other: &BitSet<I>) -> bool {
        let mut changed = false;
        for (i, a) in self.words.iter_mut().enumerate() {
            let new = *a & other.words.get(i).copied().unwrap_or(0);
            changed |= new != *a;
            *a = new;
        }
        changed
    }

    /// `self &= !other`; returns `true` when `self` changed.
    pub fn subtract(&mut self, other: &BitSet<I>) -> bool {
        let mut changed = false;
        for (a, &b) in self.words.iter_mut().zip(&other.words) {
            let new = *a & !b;
            changed |= new != *a;
            *a = new;
        }
        changed
    }

    /// Members in increasing order.
    pub fn iter(&self) -> impl Iterator<Item = I> + '_ {
        self.words.iter().enumerate().flat_map(|(i, &w)| WordBits { word: w, base: i * 64 }).map(I::new)
    }
}

impl<I: Idx> Default for BitSet<I> {
    fn default() -> Self {
        Self::new()
    }
}

/// Equality is set equality: trailing zero words do not matter.
impl<I: Idx> PartialEq for BitSet<I> {
    fn eq(&self, other: &Self) -> bool {
        let n = self.words.len().max(other.words.len());
        (0..n).all(|i| self.words.get(i).copied().unwrap_or(0) == other.words.get(i).copied().unwrap_or(0))
    }
}

impl<I: Idx> Eq for BitSet<I> {}

impl<I: Idx> fmt::Debug for BitSet<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl<I: Idx> FromIterator<I> for BitSet<I> {
    fn from_iter<It: IntoIterator<Item = I>>(iter: It) -> Self {
        let mut set = BitSet::new();
        for id in iter {
            set.insert(id);
        }
        set
    }
}

#[inline]
fn split(index: usize) -> (usize, u64) {
    (index / 64, 1u64 << (index % 64))
}

struct WordBits {
    word: u64,
    base: usize,
}

impl Iterator for WordBits {
    type Item = usize;
    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.word == 0 {
            return None;
        }
        let bit = self.word.trailing_zeros() as usize;
        self.word &= self.word - 1;
        Some(self.base + bit)
    }
}

/// A set of small integers below `64 * W`, stored inline. `Copy`, usable in `const` tables.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FixedBitSet<const W: usize> {
    words: [u64; W],
}

impl<const W: usize> FixedBitSet<W> {
    pub const EMPTY: Self = FixedBitSet { words: [0; W] };
    /// Number of distinct members the set can hold.
    pub const CAPACITY: usize = 64 * W;

    pub const fn new() -> Self {
        Self::EMPTY
    }

    /// The set of the given members. Panics (at compile time in `const` context) on a member that
    /// does not fit.
    pub const fn from_slice(members: &[usize]) -> Self {
        let mut set = Self::EMPTY;
        let mut i = 0;
        while i < members.len() {
            set = set.with(members[i]);
            i += 1;
        }
        set
    }

    /// `self` plus `index`. Panics when `index >= CAPACITY`.
    #[inline]
    pub const fn with(mut self, index: usize) -> Self {
        self.words[index / 64] |= 1 << (index % 64);
        self
    }

    /// Adds `index`; returns `true` when it was not present. Panics when `index >= CAPACITY`.
    #[inline]
    pub fn insert(&mut self, index: usize) -> bool {
        let mask = 1u64 << (index % 64);
        let old = self.words[index / 64];
        self.words[index / 64] = old | mask;
        old & mask == 0
    }

    /// Removes `index`; returns `true` when it was present.
    #[inline]
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= Self::CAPACITY {
            return false;
        }
        let mask = 1u64 << (index % 64);
        let old = self.words[index / 64];
        self.words[index / 64] = old & !mask;
        old & mask != 0
    }

    /// Membership; `false` for an index beyond the capacity.
    #[inline]
    pub const fn contains(&self, index: usize) -> bool {
        index < 64 * W && self.words[index / 64] & (1 << (index % 64)) != 0
    }

    pub const fn is_empty(&self) -> bool {
        let mut i = 0;
        while i < W {
            if self.words[i] != 0 {
                return false;
            }
            i += 1;
        }
        true
    }

    pub const fn count(&self) -> usize {
        let mut n = 0;
        let mut i = 0;
        while i < W {
            n += self.words[i].count_ones() as usize;
            i += 1;
        }
        n
    }

    #[inline]
    pub const fn union(mut self, other: Self) -> Self {
        let mut i = 0;
        while i < W {
            self.words[i] |= other.words[i];
            i += 1;
        }
        self
    }

    #[inline]
    pub const fn intersection(mut self, other: Self) -> Self {
        let mut i = 0;
        while i < W {
            self.words[i] &= other.words[i];
            i += 1;
        }
        self
    }

    /// Members of `self` that are not in `other`.
    #[inline]
    pub const fn difference(mut self, other: Self) -> Self {
        let mut i = 0;
        while i < W {
            self.words[i] &= !other.words[i];
            i += 1;
        }
        self
    }

    pub const fn is_subset(&self, other: &Self) -> bool {
        let mut i = 0;
        while i < W {
            if self.words[i] & !other.words[i] != 0 {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Members in increasing order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + use<W> {
        let words = self.words;
        (0..W).flat_map(move |i| WordBits { word: words[i], base: i * 64 })
    }
}

impl<const W: usize> Default for FixedBitSet<W> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<const W: usize> fmt::Debug for FixedBitSet<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growable_insert_remove_iterate() {
        let mut s: BitSet = BitSet::new();
        assert!(s.is_empty());
        assert!(s.insert(3));
        assert!(!s.insert(3));
        assert!(s.insert(200));
        assert!(s.contains(3) && s.contains(200) && !s.contains(4) && !s.contains(100_000));
        assert_eq!(s.count(), 2);
        assert_eq!(s.iter().collect::<Vec<_>>(), vec![3, 200]);
        assert!(s.remove(3));
        assert!(!s.remove(3));
        assert!(!s.remove(9999));
        s.clear();
        assert!(s.is_empty());
    }

    #[test]
    fn growable_set_algebra() {
        let a: BitSet = [1, 5, 64].into_iter().collect();
        let b: BitSet = [5, 300].into_iter().collect();
        let mut u = a.clone();
        assert!(u.union_with(&b));
        assert!(!u.union_with(&b));
        assert_eq!(u.iter().collect::<Vec<_>>(), vec![1, 5, 64, 300]);
        let mut i = a.clone();
        assert!(i.intersect_with(&b));
        assert_eq!(i.iter().collect::<Vec<_>>(), vec![5]);
        let mut d = u.clone();
        assert!(d.subtract(&b));
        assert_eq!(d.iter().collect::<Vec<_>>(), vec![1, 64]);
        // Equality ignores capacity.
        let mut long: BitSet = BitSet::with_len(1000);
        long.insert(5);
        assert_eq!(long, i);
        long.reset(10);
        assert!(long.is_empty());
    }

    #[test]
    fn fixed_set() {
        const S: FixedBitSet<4> = FixedBitSet::from_slice(&[0, 63, 64, 255]);
        assert_eq!(S.count(), 4);
        assert!(S.contains(255) && !S.contains(1) && !S.contains(256) && !S.contains(100_000));
        assert_eq!(S.iter().collect::<Vec<_>>(), vec![0, 63, 64, 255]);
        let mut t = FixedBitSet::<4>::new();
        assert!(t.is_empty());
        assert!(t.insert(64));
        assert!(!t.insert(64));
        assert!(t.is_subset(&S));
        assert_eq!(S.intersection(t), t);
        assert_eq!(S.difference(t).count(), 3);
        assert_eq!(t.union(S), S);
        assert!(t.remove(64) && !t.remove(64) && !t.remove(4096));
        assert_eq!(format!("{:?}", FixedBitSet::<1>::from_slice(&[2, 4])), "{2, 4}");
    }
}
