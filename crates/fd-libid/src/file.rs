//! Signature files: the on-disk format, reading, writing and merging (docs/internals/LIBID.md,
//! section 3).
//!
//! Little-endian throughout:
//!
//! ```text
//! header   magic "FDLIBSIG", version u32, entries u32, names u32, libraries u32,
//!          meta bytes u32, name bytes u32                                       (32 bytes)
//! meta     UTF-8 `key=value` lines (toolset, builds, family, origin)
//! libraries  per library: u16 length, bytes
//! names    (names + 1) u32 offsets into the name bytes, then the name bytes
//! entries  40 bytes each, sorted: code u64, data u64, calls u64, len u32, name u32,
//!          library u16, flags u16, reserved u32
//! ```
//!
//! An entry says: a function of `len` bytes whose masked code hashes to `code` and whose data
//! context hashes to `data` is library function `name` (or, with [`OWN`], is code of a
//! program's own: a look-alike that names nothing). Lookup is a probe of a table indexed by the
//! top bits of `code`, built when the file is read (a few microseconds); every other check of
//! the bytes happens then too, so that nothing read from a file can panic later.

use std::borrow::Cow;
use std::fmt;

use rustc_hash::FxHashMap;

pub const MAGIC: &[u8; 8] = b"FDLIBSIG";
pub const VERSION: u32 = 1;
const HEADER: usize = 32;
const ENTRY: usize = 40;

/// The entry describes code of a program's own (or of a library not described), not a library
/// function: a library function that hashes the same is ambiguous.
pub const OWN: u16 = 1;
/// `Entry::calls` is valid: every function the entry's code calls had a name.
pub const CALLS: u16 = 2;

/// No name (an [`OWN`] entry).
pub const NO_NAME: u32 = u32::MAX;

/// One signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Entry {
    pub code: u64,
    pub data: u64,
    pub calls: u64,
    pub len: u32,
    pub name: u32,
    pub library: u16,
    pub flags: u16,
}

/// What a file says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    /// The compiler family the programs were built with (`msvc`, `gnu`, `llvm`): a file is only
    /// tried on programs of its family.
    pub family: String,
    /// Toolset versions (`14.38`), sorted.
    pub toolsets: Vec<String>,
    /// The compiler builds that made the library objects (`19.38.33030`), sorted: what a
    /// program's Rich header is compared with.
    pub builds: Vec<String>,
    /// Where the signatures come from, one line per input.
    pub origin: Vec<String>,
    /// Per library (`libcmt`, `libucrt`, `vcruntime140.dll`): the compiler builds of its objects.
    pub libraries: Vec<(String, Vec<String>)>,
    /// What part of the runtime the file describes: `ucrt` (the Windows SDK's universal C
    /// runtime, whose builds follow the SDK), `vc` (the toolset's own libraries), or empty.
    /// Files are chosen for a program per component.
    pub component: String,
    /// The toolsets of the programs the file was built from (a UCRT file's: the toolsets its
    /// build was linked with, which is how a program without a Rich header chooses one).
    pub linked: Vec<String>,
}

impl Meta {
    fn write(&self, out: &mut String) {
        use std::fmt::Write as _;
        let _ = writeln!(out, "family={}", self.family);
        let _ = writeln!(out, "toolsets={}", self.toolsets.join(" "));
        let _ = writeln!(out, "builds={}", self.builds.join(" "));
        let _ = writeln!(out, "component={}", self.component);
        let _ = writeln!(out, "linked={}", self.linked.join(" "));
        for (name, builds) in &self.libraries {
            let _ = writeln!(out, "library={name} {}", builds.join(" "));
        }
        for line in &self.origin {
            let _ = writeln!(out, "origin={}", line.replace('\n', " "));
        }
    }

    fn parse(text: &str) -> Meta {
        let mut meta = Meta::default();
        let words = |v: &str| v.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match key {
                "family" => meta.family = value.to_string(),
                "toolsets" => meta.toolsets = words(value),
                "builds" => meta.builds = words(value),
                "component" => meta.component = value.to_string(),
                "linked" => meta.linked = words(value),
                "library" => {
                    let mut w = words(value);
                    if !w.is_empty() {
                        let name = w.remove(0);
                        meta.libraries.push((name, w));
                    }
                }
                "origin" => meta.origin.push(value.to_string()),
                _ => {}
            }
        }
        meta
    }

    /// Adds `other`'s libraries and origin lines.
    pub fn absorb(&mut self, other: &Meta) {
        if self.family.is_empty() {
            self.family.clone_from(&other.family);
        }
        for (name, builds) in &other.libraries {
            match self.libraries.iter_mut().find(|l| l.0 == *name) {
                Some(l) => l.1.extend(builds.iter().cloned()),
                None => self.libraries.push((name.clone(), builds.clone())),
            }
        }
        for line in &other.origin {
            if !self.origin.contains(line) {
                self.origin.push(line.clone());
            }
        }
        self.linked.extend(other.linked.iter().cloned());
        self.derive();
    }

    /// The builds, toolsets and component from the libraries.
    pub fn derive(&mut self) {
        self.linked.sort();
        self.linked.dedup();
        self.libraries.sort();
        for (_, builds) in &mut self.libraries {
            builds.sort();
            builds.dedup();
        }
        let ucrt = |name: &str| name.contains("ucrt");
        self.builds = self.libraries.iter().flat_map(|l| l.1.iter().cloned()).collect();
        self.builds.sort();
        self.builds.dedup();
        let own: Vec<String> =
            self.libraries.iter().filter(|l| !ucrt(&l.0)).flat_map(|l| l.1.iter().cloned()).collect();
        self.toolsets = crate::build::toolsets_of(&own);
        self.component = if self.family != "msvc" || self.libraries.is_empty() {
            String::new()
        } else if self.libraries.iter().all(|l| ucrt(&l.0)) {
            "ucrt".to_string()
        } else {
            "vc".to_string()
        };
    }
}

/// Why a file cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileError {
    NotSignatures,
    Version(u32),
    Malformed(&'static str),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FileError::NotSignatures => f.write_str("not a fast-decomp signature file"),
            FileError::Version(v) => {
                write!(f, "signature file version {v}; this build reads version {VERSION}")
            }
            FileError::Malformed(what) => write!(f, "malformed signature file: {what}"),
        }
    }
}

impl std::error::Error for FileError {}

/// A signature file, read.
#[derive(Clone, Debug)]
pub struct SigFile {
    bytes: Cow<'static, [u8]>,
    pub meta: Meta,
    /// The names and libraries, checked to be UTF-8 once.
    text: String,
    libraries: Vec<(u32, u32)>,
    /// Per name, its range in `text`.
    names: Vec<(u32, u32)>,
    entries: Vec<Entry>,
    /// Per value of the top `BUCKET_BITS` bits of `code`, the first entry with it (and one more
    /// at the end).
    buckets: Vec<u32>,
}

const BUCKET_BITS: u32 = 12;

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let b = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(b)
    }

    fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8).map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
}

impl SigFile {
    /// Reads a file's bytes, checking every count, offset and string.
    pub fn parse(bytes: Cow<'static, [u8]>) -> Result<SigFile, FileError> {
        let data: &[u8] = &bytes;
        if !data.starts_with(MAGIC) {
            return Err(FileError::NotSignatures);
        }
        let bad = |what| FileError::Malformed(what);
        let mut r = Reader { data, pos: MAGIC.len() };
        let version = r.u32().ok_or(bad("header"))?;
        if version != VERSION {
            return Err(FileError::Version(version));
        }
        let (Some(n_entries), Some(n_names), Some(n_libs), Some(meta_len), Some(names_len)) =
            (r.u32(), r.u32(), r.u32(), r.u32(), r.u32())
        else {
            return Err(bad("header"));
        };
        debug_assert_eq!(r.pos, HEADER);
        let meta = r.bytes(meta_len as usize).ok_or(bad("meta"))?;
        let meta = Meta::parse(std::str::from_utf8(meta).map_err(|_| bad("meta is not UTF-8"))?);
        let mut strings = String::new();
        let mut libraries = Vec::new();
        for _ in 0..n_libs {
            let len = r.u16().ok_or(bad("libraries"))?;
            let text = r.bytes(usize::from(len)).ok_or(bad("libraries"))?;
            let text = std::str::from_utf8(text).map_err(|_| bad("library name is not UTF-8"))?;
            libraries.push((strings.len() as u32, u32::from(len)));
            strings.push_str(text);
        }
        let offsets_len =
            (n_names as usize).checked_add(1).and_then(|n| n.checked_mul(4)).ok_or(bad("names"))?;
        let offsets = r.bytes(offsets_len).ok_or(bad("name offsets"))?;
        let text = r.bytes(names_len as usize).ok_or(bad("names"))?;
        let text_at = strings.len() as u32;
        strings.push_str(std::str::from_utf8(text).map_err(|_| bad("names are not UTF-8"))?);
        let mut names = Vec::with_capacity(n_names as usize);
        let mut prev = 0u32;
        for k in 0..n_names as usize {
            let off = |i: usize| {
                u32::from_le_bytes([
                    offsets[4 * i],
                    offsets[4 * i + 1],
                    offsets[4 * i + 2],
                    offsets[4 * i + 3],
                ])
            };
            let (start, end) = (off(k), off(k + 1));
            if start != prev || end < start || end as usize > text.len() {
                return Err(bad("name offsets"));
            }
            if !strings.is_char_boundary((text_at + start) as usize)
                || !strings.is_char_boundary((text_at + end) as usize)
            {
                return Err(bad("name offsets"));
            }
            names.push((text_at + start, end - start));
            prev = end;
        }
        let total = (n_entries as usize).checked_mul(ENTRY).ok_or(bad("entries"))?;
        if data.len().saturating_sub(r.pos) != total {
            return Err(bad("entries"));
        }
        let mut entries = Vec::with_capacity(n_entries as usize);
        for _ in 0..n_entries {
            let (
                Some(code),
                Some(data_hash),
                Some(calls),
                Some(len),
                Some(name),
                Some(library),
                Some(flags),
                Some(_),
            ) = (r.u64(), r.u64(), r.u64(), r.u32(), r.u32(), r.u16(), r.u16(), r.u32())
            else {
                return Err(bad("entries"));
            };
            if (name != NO_NAME && name >= n_names) || u32::from(library) >= n_libs.max(1) {
                return Err(bad("entry refers to no name or library"));
            }
            if (name == NO_NAME) != (flags & OWN != 0) {
                return Err(bad("entry flags"));
            }
            entries.push(Entry { code, data: data_hash, calls, len, name, library, flags });
        }
        if !entries.is_sorted() {
            return Err(bad("entries not sorted"));
        }
        let buckets = bucket_index(&entries);
        Ok(SigFile { bytes, meta, text: strings, libraries, names, entries, buckets })
    }

    fn text(&self, (at, len): (u32, u32)) -> &str {
        self.text.get(at as usize..(at + len) as usize).unwrap_or("")
    }

    pub fn name(&self, index: u32) -> &str {
        self.names.get(index as usize).map_or("", |&span| self.text(span))
    }

    pub fn library(&self, index: u16) -> &str {
        self.libraries.get(usize::from(index)).map_or("", |&span| self.text(span))
    }

    pub fn num_names(&self) -> usize {
        self.names.len()
    }

    pub fn num_libraries(&self) -> usize {
        self.libraries.len()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn size(&self) -> usize {
        self.bytes.len()
    }

    /// The indices of the entries whose code hash is `code`.
    pub fn lookup(&self, code: u64) -> std::ops::Range<usize> {
        let b = (code >> (64 - BUCKET_BITS)) as usize;
        let (Some(&lo), Some(&hi)) = (self.buckets.get(b), self.buckets.get(b + 1)) else { return 0..0 };
        let (lo, hi) = (lo as usize, hi as usize);
        let bucket = self.entries.get(lo..hi).unwrap_or(&[]);
        let start = bucket.partition_point(|e| e.code < code);
        let end = start + bucket[start..].partition_point(|e| e.code == code);
        lo + start..lo + end
    }

    /// The lengths of the entries' functions, sorted, once each.
    pub fn lengths(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.entries.iter().map(|e| e.len).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn entry(&self, index: u32) -> Option<&Entry> {
        self.entries.get(index as usize)
    }
}

fn bucket_index(entries: &[Entry]) -> Vec<u32> {
    let n = 1usize << BUCKET_BITS;
    let mut buckets = Vec::with_capacity(n + 1);
    let mut k = 0usize;
    for b in 0..n {
        while k < entries.len() && ((entries[k].code >> (64 - BUCKET_BITS)) as usize) < b {
            k += 1;
        }
        buckets.push(k as u32);
    }
    buckets.push(entries.len() as u32);
    buckets
}

/// A signature file being made: names and libraries interned, entries in any order.
#[derive(Clone, Debug, Default)]
pub struct Builder {
    pub meta: Meta,
    names: Vec<String>,
    name_index: FxHashMap<String, u32>,
    libraries: Vec<String>,
    pub entries: Vec<Entry>,
}

/// What a merge did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeStats {
    /// Entries read from the inputs.
    pub read: usize,
    /// Entries equal to another one (the same signature and name), kept once.
    pub duplicates: usize,
    /// Signatures (code, length and data context) that several names share: kept as one group
    /// that names nothing (`Matcher` lists its names as candidates).
    pub conflicts: usize,
    /// Entries of programs' own code that no library entry looks like, dropped.
    pub own_dropped: usize,
}

impl Builder {
    pub fn intern_name(&mut self, name: &str) -> u32 {
        if let Some(&i) = self.name_index.get(name) {
            return i;
        }
        let i = self.names.len() as u32;
        self.names.push(name.to_string());
        self.name_index.insert(name.to_string(), i);
        i
    }

    pub fn intern_library(&mut self, library: &str) -> u16 {
        if let Some(i) = self.libraries.iter().position(|l| l == library) {
            return i as u16;
        }
        self.libraries.push(library.to_string());
        (self.libraries.len() - 1) as u16
    }

    pub fn name(&self, index: u32) -> &str {
        self.names.get(index as usize).map_or("", String::as_str)
    }

    /// Keeps the entries of these libraries (and the own-code entries).
    pub fn retain_libraries(&mut self, keep: &[&str]) {
        let libraries = &self.libraries;
        self.entries.retain(|e| {
            e.flags & OWN != 0
                || libraries.get(usize::from(e.library)).is_some_and(|l| keep.contains(&l.as_str()))
        });
        self.meta.libraries.retain(|l| keep.contains(&l.0.as_str()));
        self.meta.derive();
    }

    /// Adds every entry of `file`.
    pub fn add_file(&mut self, file: &SigFile) {
        self.meta.absorb(&file.meta);
        for e in file.entries() {
            let name = if e.name == NO_NAME { NO_NAME } else { self.intern_name(file.name(e.name)) };
            let library = self.intern_library(file.library(e.library));
            self.entries.push(Entry { name, library, ..*e });
        }
    }

    /// Sorts the entries, keeps one of equal ones (the same signature and name, any library),
    /// and drops the own-code entries no library entry has the code hash and length of.
    pub fn normalize(&mut self) -> MergeStats {
        let mut stats = MergeStats { read: self.entries.len(), ..MergeStats::default() };
        let key = |e: &Entry| (e.code, e.len, e.data, e.calls, e.flags, e.name);
        self.entries.sort_unstable_by(|a, b| {
            (a.code, a.len, a.data, a.calls, a.flags, a.name, a.library)
                .cmp(&(b.code, b.len, b.data, b.calls, b.flags, b.name, b.library))
        });
        let before = self.entries.len();
        self.entries.dedup_by(|b, a| key(a) == key(b));
        stats.duplicates = before - self.entries.len();
        // Own-code entries matter only beside a library entry of the same code and length.
        let mut keep = vec![true; self.entries.len()];
        let mut i = 0;
        while i < self.entries.len() {
            let (code, len) = (self.entries[i].code, self.entries[i].len);
            let mut j = i;
            while j < self.entries.len() && self.entries[j].code == code && self.entries[j].len == len {
                j += 1;
            }
            let group = &self.entries[i..j];
            if group.iter().all(|e| e.flags & OWN != 0) {
                keep[i..j].iter_mut().for_each(|k| *k = false);
                stats.own_dropped += j - i;
            } else {
                // Several names for one signature (code, length and data context).
                let mut k = i;
                while k < j {
                    let data = self.entries[k].data;
                    let mut m = k;
                    let mut first = None;
                    let mut several = false;
                    while m < j && self.entries[m].data == data {
                        let e = &self.entries[m];
                        if e.flags & OWN == 0 {
                            several |= first.is_some_and(|n| n != e.name);
                            first = first.or(Some(e.name));
                        }
                        m += 1;
                    }
                    stats.conflicts += usize::from(several);
                    k = m;
                }
            }
            i = j;
        }
        let mut k = 0;
        self.entries.retain(|_| {
            k += 1;
            keep[k - 1]
        });
        stats
    }

    /// The file's bytes (entries normalized first).
    pub fn write(&mut self) -> Vec<u8> {
        self.normalize();
        // Names in first-use order of the sorted entries, unused ones dropped: the bytes
        // depend only on the entries.
        let mut remap = vec![NO_NAME; self.names.len()];
        let mut names: Vec<&str> = Vec::new();
        let mut lib_remap = vec![u16::MAX; self.libraries.len()];
        let mut libs: Vec<&str> = Vec::new();
        let mut entries = self.entries.clone();
        for e in &mut entries {
            if e.name != NO_NAME {
                let slot = &mut remap[e.name as usize];
                if *slot == NO_NAME {
                    *slot = names.len() as u32;
                    names.push(&self.names[e.name as usize]);
                }
                e.name = *slot;
            }
            let slot = &mut lib_remap[usize::from(e.library)];
            if *slot == u16::MAX {
                *slot = libs.len() as u16;
                libs.push(&self.libraries[usize::from(e.library)]);
            }
            e.library = *slot;
        }
        entries.sort_unstable();
        if libs.is_empty() {
            libs.push("");
        }
        let mut meta = String::new();
        self.meta.write(&mut meta);
        let names_len: usize = names.iter().map(|n| n.len()).sum();
        let mut out =
            Vec::with_capacity(HEADER + meta.len() + names_len + 4 * names.len() + ENTRY * entries.len());
        out.extend_from_slice(MAGIC);
        for v in [
            VERSION,
            entries.len() as u32,
            names.len() as u32,
            libs.len() as u32,
            meta.len() as u32,
            names_len as u32,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(meta.as_bytes());
        for lib in &libs {
            let lib = &lib.as_bytes()[..lib.len().min(usize::from(u16::MAX))];
            out.extend_from_slice(&(lib.len() as u16).to_le_bytes());
            out.extend_from_slice(lib);
        }
        let mut at = 0u32;
        out.extend_from_slice(&at.to_le_bytes());
        for n in &names {
            at += n.len() as u32;
            out.extend_from_slice(&at.to_le_bytes());
        }
        for n in &names {
            out.extend_from_slice(n.as_bytes());
        }
        for e in &entries {
            out.extend_from_slice(&e.code.to_le_bytes());
            out.extend_from_slice(&e.data.to_le_bytes());
            out.extend_from_slice(&e.calls.to_le_bytes());
            out.extend_from_slice(&e.len.to_le_bytes());
            out.extend_from_slice(&e.name.to_le_bytes());
            out.extend_from_slice(&e.library.to_le_bytes());
            out.extend_from_slice(&e.flags.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        out
    }
}

/// Merges files: every entry of every input; equal entries once; own-code entries that no
/// library entry looks like dropped. Conflicting names stay as a group that names nothing.
pub fn merge(files: &[&SigFile]) -> (Builder, MergeStats) {
    let mut b = Builder::default();
    for f in files {
        b.add_file(f);
    }
    let stats = b.normalize();
    (b, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(b: &mut Builder, code: u64, data: u64, len: u32, name: Option<&str>, lib: &str) -> Entry {
        let library = b.intern_library(lib);
        match name {
            Some(n) => Entry { code, data, calls: 0, len, name: b.intern_name(n), library, flags: 0 },
            None => Entry { code, data, calls: 0, len, name: NO_NAME, library, flags: OWN },
        }
    }

    fn sample() -> Builder {
        let mut b = Builder::default();
        b.meta.family = "msvc".into();
        b.meta.libraries = vec![("libcmt".into(), vec!["19.38.33030".into()])];
        b.meta.origin.push("a test".into());
        b.meta.derive();
        let es = [
            entry(&mut b, 0x8000_0000_0000_0001, 7, 40, Some("memcpy"), "libcmt"),
            entry(&mut b, 0x1000_0000_0000_0002, 8, 20, Some("strlen"), "libcmt"),
            entry(&mut b, 0x1000_0000_0000_0002, 8, 20, Some("wcslen"), "libcmt"),
            entry(&mut b, 0x1000_0000_0000_0002, 8, 20, Some("strlen"), "libcmt"),
            entry(&mut b, 0x1000_0000_0000_0002, 9, 20, None, ""),
            entry(&mut b, 0x2000_0000_0000_0003, 9, 12, None, ""),
        ];
        b.entries.extend(es);
        b
    }

    #[test]
    fn round_trip() {
        let mut b = sample();
        let stats = b.normalize();
        assert_eq!(stats, MergeStats { read: 6, duplicates: 1, conflicts: 1, own_dropped: 1 });
        let bytes = b.write();
        let f = SigFile::parse(Cow::Owned(bytes.clone())).unwrap();
        assert_eq!(f.meta.family, "msvc");
        assert_eq!(f.meta.toolsets, vec!["14.38"]);
        assert_eq!(f.meta.component, "vc");
        assert_eq!(f.entries().len(), 4);
        let names: Vec<&str> = f
            .lookup(0x1000_0000_0000_0002)
            .filter_map(|i| f.entry(i as u32))
            .map(|e| f.name(e.name))
            .collect();
        assert_eq!(names, vec!["strlen", "wcslen", ""]);
        assert_eq!(f.lookup(0x8000_0000_0000_0001).len(), 1);
        assert!(f.lookup(0x8000_0000_0000_0002).is_empty());
        assert_eq!(f.lengths(), vec![20, 40]);
        // Writing what was read gives the same bytes.
        let (mut again, _) = merge(&[&f]);
        assert_eq!(again.write(), bytes);
    }

    #[test]
    fn malformed_files_are_refused_without_panic() {
        let bytes = sample().write();
        assert_eq!(SigFile::parse(Cow::Borrowed(b"")).err(), Some(FileError::NotSignatures));
        let mut v = bytes.clone();
        v[8] = 9;
        assert_eq!(SigFile::parse(Cow::Owned(v)).err(), Some(FileError::Version(9)));
        for cut in 0..bytes.len() {
            assert!(SigFile::parse(Cow::Owned(bytes[..cut].to_vec())).is_err());
        }
        // Every byte changed in turn: an error or a file whose every accessor answers.
        let mut seed = 0x1234_5678u64;
        for k in 0..bytes.len() * 4 {
            seed = crate::hash::mix(seed ^ k as u64);
            let mut v = bytes.clone();
            let at = (seed as usize) % v.len();
            v[at] ^= (seed >> 32) as u8 | 1;
            if let Ok(f) = SigFile::parse(Cow::Owned(v)) {
                for (i, e) in f.entries().iter().enumerate() {
                    let _ = (f.name(e.name), f.library(e.library), f.lookup(e.code), f.entry(i as u32));
                }
            }
        }
    }
}
