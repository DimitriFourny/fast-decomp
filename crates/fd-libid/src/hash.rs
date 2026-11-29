//! The 64-bit hash of signatures and names. It is part of the file format (a file stores its
//! values): fixed across machines, runs and versions of the program; a change of it is a new
//! format version.

/// splitmix64's finalizer: every input bit reaches every output bit.
pub(crate) const fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// A streaming hash: bytes are packed into 8-byte words, each word mixed into the state.
#[derive(Clone, Copy, Debug)]
pub struct Hasher {
    state: u64,
    word: u64,
    /// Bytes written in all.
    len: u64,
}

impl Default for Hasher {
    fn default() -> Self {
        Hasher::new(0)
    }
}

impl Hasher {
    /// A hasher whose result also depends on `seed` (one seed per kind of value).
    pub const fn new(seed: u64) -> Hasher {
        Hasher { state: mix(seed ^ 0x6a09_e667_f3bc_c908), word: 0, len: 0 }
    }

    #[inline]
    pub fn byte(&mut self, b: u8) {
        self.word |= u64::from(b) << (8 * (self.len & 7));
        self.len += 1;
        if self.len & 7 == 0 {
            self.state = mix(self.state ^ self.word).wrapping_add(self.len);
            self.word = 0;
        }
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        // Up to a word boundary byte by byte, then whole words: the same result, faster.
        while self.len & 7 != 0 {
            let Some((&b, tail)) = rest.split_first() else { return };
            self.byte(b);
            rest = tail;
        }
        let (words, tail) = rest.as_chunks::<8>();
        for w in words {
            self.len += 8;
            self.state = mix(self.state ^ u64::from_le_bytes(*w)).wrapping_add(self.len);
        }
        for &b in tail {
            self.byte(b);
        }
    }

    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }

    /// A string with its length, so that a sequence of strings hashes unambiguously.
    pub fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.bytes(s.as_bytes());
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn finish(&self) -> u64 {
        mix(self.state ^ self.word ^ mix(self.len))
    }
}

/// The hash of a name, as stored for the names of callees.
pub fn name_hash(name: &str) -> u64 {
    let mut h = Hasher::new(3);
    h.str(name);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_values() {
        // The format stores these values: they must never change (an independent Python
        // implementation of the same definition gives them too).
        assert_eq!(Hasher::new(0).finish(), 0x83cd_62b9_6d17_d778);
        let mut h = Hasher::new(1);
        h.bytes(b"\x48\x8b\xc4\xc3");
        assert_eq!(h.finish(), 0xecf9_4ef1_7a86_28a6);
        assert_eq!(name_hash("memcpy"), 0x32eb_3c68_70ea_a175);
    }

    #[test]
    fn words_and_bytes_hash_alike() {
        let data: Vec<u8> = (0..100u8).map(|b| b.wrapping_mul(37)).collect();
        let mut whole = Hasher::new(5);
        whole.bytes(&data);
        for split in [0, 1, 3, 7, 8, 9, 50, 99] {
            let mut parts = Hasher::new(5);
            parts.bytes(&data[..split]);
            parts.bytes(&data[split..]);
            let mut single = Hasher::new(5);
            data.iter().for_each(|&b| single.byte(b));
            assert_eq!(parts.finish(), whole.finish());
            assert_eq!(single.finish(), whole.finish());
        }
    }

    #[test]
    fn order_and_length_matter() {
        let hash = |b: &[u8]| {
            let mut h = Hasher::new(1);
            h.bytes(b);
            h.finish()
        };
        assert_ne!(hash(b"ab"), hash(b"ba"));
        assert_ne!(hash(b"a"), hash(b"a\0"));
        assert_ne!(hash(b""), hash(b"\0"));
        assert_ne!(hash(&[0; 8]), hash(&[0; 16]));
    }
}
