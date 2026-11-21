//! Hashing for the name tables: an Fx-style multiplicative hash (the function `rustc-hash`
//! implements, written out so this crate has no dependency) and an insert-only string index.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Default, Clone, Copy)]
pub(crate) struct FxHasher(u64);

const SEED: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FxHasher {
    /// Names and type codes are short: the tail is read as one (overlapping) word instead of
    /// byte by byte, and the length keeps "ab" and "ab\0" apart.
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let length = bytes.len() as u64;
        if let Some(last) = bytes.last_chunk::<8>() {
            let (chunks, rest) = bytes.as_chunks::<8>();
            for chunk in chunks {
                self.add(u64::from_le_bytes(*chunk));
            }
            if !rest.is_empty() {
                self.add(u64::from_le_bytes(*last));
            }
            self.add(length);
        } else if let (Some(first), Some(last)) = (bytes.first_chunk::<4>(), bytes.last_chunk::<4>()) {
            let (low, high) = (u32::from_le_bytes(*first), u32::from_le_bytes(*last));
            self.add(u64::from(low) | u64::from(high) << 32);
            self.add(length);
        } else if let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) {
            let middle = bytes.get(bytes.len() / 2).copied().unwrap_or(0);
            self.add(u64::from(first) | u64::from(middle) << 8 | u64::from(last) << 16 | length << 24);
        }
    }
    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }
    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }
    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }
    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }
    /// The multiplication leaves the low bits weak (they depend only on the low bits of the last
    /// word), and `HashMap` picks its bucket from the low bits: move the well-mixed high bits
    /// down, as rustc-hash 2 does.
    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[inline]
fn hash_str(text: &str) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write(text.as_bytes());
    // Unrotated: `StrIndex` takes its slot from the high bits.
    hasher.0
}

const EMPTY: u32 = u32::MAX;

/// Insert-only map from a borrowed name to a `u32`, open addressing with linear probing.
/// Lookups hash the key once and compare a few slots: no allocation.
pub(crate) struct StrIndex<'a> {
    slots: Vec<(&'a str, u32)>,
    len: usize,
}

impl<'a> StrIndex<'a> {
    pub(crate) fn with_capacity(entries: usize) -> Self {
        let slots = (entries.max(4) * 2).next_power_of_two();
        StrIndex { slots: vec![("", EMPTY); slots], len: 0 }
    }

    /// The first probe position: the hash's high bits, which the multiplication mixes best.
    #[inline]
    fn start(&self, name: &str) -> usize {
        (hash_str(name) >> (64 - self.slots.len().trailing_zeros())) as usize
    }

    #[inline]
    pub(crate) fn get(&self, name: &str) -> Option<u32> {
        let mask = self.slots.len() - 1;
        let mut at = self.start(name);
        loop {
            let (key, value) = *self.slots.get(at)?;
            if value == EMPTY {
                return None;
            }
            if key == name {
                return Some(value);
            }
            at = (at + 1) & mask;
        }
    }

    /// Inserts `name -> value` unless `name` is present; returns the value now stored for it.
    pub(crate) fn insert(&mut self, name: &'a str, value: u32) -> u32 {
        debug_assert_ne!(value, EMPTY);
        if (self.len + 1) * 2 > self.slots.len() {
            self.grow();
        }
        let mask = self.slots.len() - 1;
        let mut at = self.start(name);
        loop {
            let slot = &mut self.slots[at];
            if slot.1 == EMPTY {
                *slot = (name, value);
                self.len += 1;
                return value;
            }
            if slot.0 == name {
                return slot.1;
            }
            at = (at + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let old = std::mem::take(&mut self.slots);
        // Quadrupling: a table that outgrew its estimate once is likely to be much larger.
        self.slots = vec![("", EMPTY); old.len() * 4];
        self.len = 0;
        for (name, value) in old {
            if value != EMPTY {
                self.insert(name, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_keeps_the_first_value_and_survives_growth() {
        let names: Vec<String> = (0..1000).map(|i| format!("name{i}")).collect();
        let mut index = StrIndex::with_capacity(1);
        for (i, name) in names.iter().enumerate() {
            assert_eq!(index.insert(name, i as u32), i as u32);
        }
        assert_eq!(index.insert("name7", 99), 7);
        assert_eq!(index.len, 1000);
        for (i, name) in names.iter().enumerate() {
            assert_eq!(index.get(name), Some(i as u32));
        }
        assert_eq!(index.get("name1000"), None);
        assert_eq!(index.get(""), None);
    }

    #[test]
    fn hash_separates_prefixes_and_padding() {
        assert_ne!(hash_str("ab"), hash_str("ab\0"));
        assert_ne!(hash_str("CreateFileA"), hash_str("CreateFileW"));
        assert_ne!(hash_str("12345678"), hash_str("123456789"));
    }
}
