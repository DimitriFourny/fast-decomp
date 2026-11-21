//! Reusable-buffer helpers: a pool of short lists and a de-duplicating worklist.

use core::marker::PhantomData;

use crate::{BitSet, Idx};

/// A list stored in a [`ListPool`]: a `(start, len)` range. Eight bytes, `Copy`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct ListRef {
    pub start: u32,
    pub len: u32,
}

impl ListRef {
    pub const EMPTY: ListRef = ListRef { start: 0, len: 0 };

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn len(self) -> usize {
        self.len as usize
    }

    #[inline]
    fn range(self) -> core::ops::Range<usize> {
        self.start as usize..self.start as usize + self.len as usize
    }
}

/// Many short lists in one vector, so that owning a list costs no allocation.
///
/// Lists are immutable in length once pushed (elements can be overwritten); a longer replacement is
/// pushed anew and the old range becomes garbage until the pool is cleared.
#[derive(Clone, Debug)]
pub struct ListPool<T: Copy> {
    items: Vec<T>,
}

impl<T: Copy> ListPool<T> {
    pub const fn new() -> Self {
        ListPool { items: Vec::new() }
    }

    /// Stores a copy of `items`.
    #[inline]
    pub fn push(&mut self, items: &[T]) -> ListRef {
        let start = self.items.len() as u32;
        self.items.extend_from_slice(items);
        ListRef { start, len: items.len() as u32 }
    }

    /// Stores the items an iterator yields.
    pub fn push_iter(&mut self, items: impl IntoIterator<Item = T>) -> ListRef {
        let start = self.items.len();
        self.items.extend(items);
        ListRef { start: start as u32, len: (self.items.len() - start) as u32 }
    }

    #[inline]
    pub fn get(&self, list: ListRef) -> &[T] {
        &self.items[list.range()]
    }

    #[inline]
    pub fn get_mut(&mut self, list: ListRef) -> &mut [T] {
        &mut self.items[list.range()]
    }

    /// Total number of stored items, garbage included.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Drops every list and keeps the allocation.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn capacity(&self) -> usize {
        self.items.capacity()
    }
}

impl<T: Copy> Default for ListPool<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// A LIFO worklist that holds each id at most once at a time.
#[derive(Clone, Debug)]
pub struct Worklist<I: Idx> {
    stack: Vec<u32>,
    queued: BitSet<usize>,
    marker: PhantomData<fn(I)>,
}

impl<I: Idx> Worklist<I> {
    pub const fn new() -> Self {
        Worklist { stack: Vec::new(), queued: BitSet::new(), marker: PhantomData }
    }

    /// Queues `id` unless it is already queued; returns `true` when it was added.
    #[inline]
    pub fn push(&mut self, id: I) -> bool {
        let added = self.queued.insert(id.index());
        if added {
            self.stack.push(id.index() as u32);
        }
        added
    }

    /// Takes the most recently queued id.
    #[inline]
    pub fn pop(&mut self) -> Option<I> {
        let index = self.stack.pop()? as usize;
        self.queued.remove(index);
        Some(I::new(index))
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    /// Empties the worklist and keeps the allocations.
    pub fn clear(&mut self) {
        self.stack.clear();
        self.queued.clear();
    }
}

impl<I: Idx> Default for Worklist<I> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_pool() {
        let mut pool: ListPool<u16> = ListPool::new();
        let a = pool.push(&[1, 2, 3]);
        let e = pool.push(&[]);
        let b = pool.push_iter([9, 8]);
        assert_eq!(pool.get(a), [1, 2, 3]);
        assert!(e.is_empty() && pool.get(e).is_empty());
        assert_eq!(pool.get(b), [9, 8]);
        pool.get_mut(a)[1] = 7;
        assert_eq!(pool.get(a), [1, 7, 3]);
        assert_eq!((pool.len(), b.len()), (5, 2));
        let capacity = pool.capacity();
        pool.clear();
        assert!(pool.is_empty());
        assert_eq!(pool.capacity(), capacity);
        assert!(ListRef::EMPTY.is_empty());
    }

    #[test]
    fn worklist_dedups() {
        let mut w: Worklist<usize> = Worklist::new();
        assert!(w.push(3));
        assert!(w.push(5));
        assert!(!w.push(3));
        assert_eq!(w.len(), 2);
        assert_eq!(w.pop(), Some(5));
        assert!(w.push(5));
        assert_eq!(w.pop(), Some(5));
        assert_eq!(w.pop(), Some(3));
        assert_eq!(w.pop(), None);
        assert!(w.push(3));
        w.clear();
        assert!(w.is_empty());
        assert!(w.push(3));
    }
}
