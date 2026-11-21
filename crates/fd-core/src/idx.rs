//! Dense `u32` ids and the containers indexed by them.

use core::fmt;
use core::hash::Hash;
use core::marker::PhantomData;
use core::ops::{Index, IndexMut};

/// A dense index type. Implemented by the newtypes [`define_id!`](crate::define_id) creates.
pub trait Idx: Copy + Eq + Ord + Hash + fmt::Debug + 'static {
    fn new(index: usize) -> Self;
    fn index(self) -> usize;
}

impl Idx for usize {
    #[inline]
    fn new(index: usize) -> Self {
        index
    }
    #[inline]
    fn index(self) -> usize {
        self
    }
}

impl Idx for u32 {
    #[inline]
    fn new(index: usize) -> Self {
        debug_assert!(index <= u32::MAX as usize);
        index as u32
    }
    #[inline]
    fn index(self) -> usize {
        self as usize
    }
}

/// Defines a `u32` id newtype implementing [`Idx`].
///
/// ```
/// fd_core::define_id! {
///     /// A node of some graph.
///     pub struct Node = "n";
/// }
/// let n = Node::from_u32(3);
/// assert_eq!(format!("{n}"), "n3");
/// assert!(Node::NONE.is_none());
/// ```
///
/// `u32::MAX` is reserved as [`NONE`](#associatedconstant.NONE), so an optional id costs four bytes;
/// `expand()` turns it into an `Option`.
#[macro_export]
macro_rules! define_id {
    ($(#[$meta:meta])* $vis:vis struct $name:ident = $prefix:literal;) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(transparent)]
        $vis struct $name(u32);

        impl $name {
            /// The reserved "no id" value.
            pub const NONE: Self = Self(u32::MAX);

            #[inline]
            pub const fn from_u32(raw: u32) -> Self {
                Self(raw)
            }
            #[inline]
            pub const fn as_u32(self) -> u32 {
                self.0
            }
            /// The id as an array index (inherent, so no trait import is needed).
            #[inline]
            pub const fn index(self) -> usize {
                self.0 as usize
            }
            #[inline]
            pub const fn is_none(self) -> bool {
                self.0 == u32::MAX
            }
            #[inline]
            pub const fn is_some(self) -> bool {
                self.0 != u32::MAX
            }
            /// `None` for [`Self::NONE`], `Some(self)` otherwise.
            #[inline]
            pub const fn expand(self) -> Option<Self> {
                if self.0 == u32::MAX { None } else { Some(self) }
            }
        }

        impl $crate::Idx for $name {
            #[inline]
            fn new(index: usize) -> Self {
                debug_assert!(index < u32::MAX as usize);
                Self(index as u32)
            }
            #[inline]
            fn index(self) -> usize {
                self.0 as usize
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                if self.is_none() {
                    write!(f, concat!($prefix, "-"))
                } else {
                    write!(f, concat!($prefix, "{}"), self.0)
                }
            }
        }

        impl ::core::fmt::Debug for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Display::fmt(self, f)
            }
        }
    };
}

/// A `Vec<T>` indexed by an id type instead of `usize`.
pub struct IdxVec<I: Idx, T> {
    raw: Vec<T>,
    marker: PhantomData<fn(I)>,
}

impl<I: Idx, T> IdxVec<I, T> {
    #[inline]
    pub const fn new() -> Self {
        IdxVec { raw: Vec::new(), marker: PhantomData }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        IdxVec { raw: Vec::with_capacity(capacity), marker: PhantomData }
    }

    /// Appends `value` and returns its id.
    #[inline]
    pub fn push(&mut self, value: T) -> I {
        let id = I::new(self.raw.len());
        self.raw.push(value);
        id
    }

    /// The id the next `push` will return.
    #[inline]
    pub fn next_id(&self) -> I {
        I::new(self.raw.len())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    /// Removes every element and keeps the allocation.
    #[inline]
    pub fn clear(&mut self) {
        self.raw.clear();
    }

    pub fn truncate(&mut self, len: usize) {
        self.raw.truncate(len);
    }

    pub fn capacity(&self) -> usize {
        self.raw.capacity()
    }

    #[inline]
    pub fn get(&self, id: I) -> Option<&T> {
        self.raw.get(id.index())
    }

    #[inline]
    pub fn get_mut(&mut self, id: I) -> Option<&mut T> {
        self.raw.get_mut(id.index())
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        &self.raw
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.raw
    }

    #[inline]
    pub fn iter(&self) -> core::slice::Iter<'_, T> {
        self.raw.iter()
    }

    #[inline]
    pub fn iter_mut(&mut self) -> core::slice::IterMut<'_, T> {
        self.raw.iter_mut()
    }

    /// All ids, in order.
    #[inline]
    pub fn ids(&self) -> impl DoubleEndedIterator<Item = I> + ExactSizeIterator + use<I, T> {
        (0..self.raw.len()).map(I::new)
    }

    #[inline]
    pub fn iter_enumerated(&self) -> impl DoubleEndedIterator<Item = (I, &T)> + ExactSizeIterator {
        self.raw.iter().enumerate().map(|(i, v)| (I::new(i), v))
    }
}

impl<I: Idx, T: Clone> IdxVec<I, T> {
    /// Resizes to `len` elements, filling new slots with `value`.
    pub fn resize(&mut self, len: usize, value: T) {
        self.raw.resize(len, value);
    }

    /// Clears, then fills with `len` copies of `value`: the usual way to reset a per-id scratch table.
    pub fn reset(&mut self, len: usize, value: T) {
        self.raw.clear();
        self.raw.resize(len, value);
    }
}

impl<I: Idx, T> Default for IdxVec<I, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<I: Idx, T: Clone> Clone for IdxVec<I, T> {
    fn clone(&self) -> Self {
        IdxVec { raw: self.raw.clone(), marker: PhantomData }
    }
}

impl<I: Idx, T: PartialEq> PartialEq for IdxVec<I, T> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl<I: Idx, T: Eq> Eq for IdxVec<I, T> {}

impl<I: Idx, T: fmt::Debug> fmt::Debug for IdxVec<I, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter_enumerated()).finish()
    }
}

impl<I: Idx, T> Index<I> for IdxVec<I, T> {
    type Output = T;
    #[inline]
    fn index(&self, id: I) -> &T {
        &self.raw[id.index()]
    }
}

impl<I: Idx, T> IndexMut<I> for IdxVec<I, T> {
    #[inline]
    fn index_mut(&mut self, id: I) -> &mut T {
        &mut self.raw[id.index()]
    }
}

impl<I: Idx, T> FromIterator<T> for IdxVec<I, T> {
    fn from_iter<It: IntoIterator<Item = T>>(iter: It) -> Self {
        IdxVec { raw: Vec::from_iter(iter), marker: PhantomData }
    }
}

/// A dense side table keyed by an id that some other container allocates.
///
/// Reading an id that was never written yields the default value; writing grows the table. This is
/// the container for per-pass facts about instructions or blocks (`SecondaryMap<Inst, u32>`).
#[derive(Clone)]
pub struct SecondaryMap<I: Idx, T: Clone> {
    raw: Vec<T>,
    default: T,
    marker: PhantomData<fn(I)>,
}

impl<I: Idx, T: Clone> SecondaryMap<I, T> {
    pub fn with_default(default: T) -> Self {
        SecondaryMap { raw: Vec::new(), default, marker: PhantomData }
    }

    /// Forgets every entry and keeps the allocation.
    pub fn clear(&mut self) {
        self.raw.clear();
    }

    /// Pre-sizes the table so that ids below `len` can be written without growing.
    pub fn resize(&mut self, len: usize) {
        self.raw.resize(len, self.default.clone());
    }

    #[inline]
    pub fn get(&self, id: I) -> &T {
        self.raw.get(id.index()).unwrap_or(&self.default)
    }

    #[inline]
    pub fn set(&mut self, id: I, value: T) {
        self[id] = value;
    }

    /// Number of slots materialised so far (one past the highest id written or resized to).
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }
}

impl<I: Idx, T: Clone + Default> SecondaryMap<I, T> {
    pub fn new() -> Self {
        Self::with_default(T::default())
    }
}

impl<I: Idx, T: Clone + Default> Default for SecondaryMap<I, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<I: Idx, T: Clone> Index<I> for SecondaryMap<I, T> {
    type Output = T;
    #[inline]
    fn index(&self, id: I) -> &T {
        self.get(id)
    }
}

impl<I: Idx, T: Clone> IndexMut<I> for SecondaryMap<I, T> {
    #[inline]
    fn index_mut(&mut self, id: I) -> &mut T {
        let index = id.index();
        if index >= self.raw.len() {
            self.raw.resize(index + 1, self.default.clone());
        }
        &mut self.raw[index]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::define_id! {
        /// Test id.
        pub struct Node = "n";
    }

    #[test]
    fn id_basics() {
        let n = Node::from_u32(7);
        assert_eq!(n.index(), 7);
        assert_eq!(n.as_u32(), 7);
        assert_eq!(format!("{n}"), "n7");
        assert_eq!(format!("{n:?}"), "n7");
        assert_eq!(format!("{}", Node::NONE), "n-");
        assert_eq!(Node::NONE.expand(), None);
        assert_eq!(n.expand(), Some(n));
        assert!(n.is_some() && !n.is_none());
        assert_eq!(core::mem::size_of::<Node>(), 4);
    }

    #[test]
    fn idx_vec() {
        let mut v: IdxVec<Node, &str> = IdxVec::new();
        assert_eq!(v.next_id(), Node::from_u32(0));
        let a = v.push("a");
        let b = v.push("b");
        assert_eq!(v[a], "a");
        v[b] = "c";
        assert_eq!(v.get(b), Some(&"c"));
        assert_eq!(v.get(Node::from_u32(2)), None);
        assert_eq!(v.ids().collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(
            v.iter_enumerated().map(|(i, s)| (i.index(), *s)).collect::<Vec<_>>(),
            [(0, "a"), (1, "c")]
        );
        let capacity = v.capacity();
        v.clear();
        assert!(v.is_empty());
        assert_eq!(v.capacity(), capacity);
        v.reset(3, "z");
        assert_eq!(v.as_slice(), ["z", "z", "z"]);
    }

    #[test]
    fn secondary_map_defaults_and_grows() {
        let mut m: SecondaryMap<Node, u32> = SecondaryMap::new();
        assert_eq!(m[Node::from_u32(100)], 0);
        assert!(m.is_empty());
        m[Node::from_u32(4)] = 9;
        assert_eq!(m.len(), 5);
        assert_eq!(*m.get(Node::from_u32(4)), 9);
        assert_eq!(m[Node::from_u32(3)], 0);
        m.clear();
        assert_eq!(m[Node::from_u32(4)], 0);
        let mut d: SecondaryMap<Node, i8> = SecondaryMap::with_default(-1);
        d.set(Node::from_u32(1), 5);
        assert_eq!((d[Node::from_u32(0)], d[Node::from_u32(1)], d[Node::from_u32(2)]), (-1, 5, -1));
    }
}
