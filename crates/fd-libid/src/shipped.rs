//! The signature files shipped with the tool, embedded (`data/`; the provenance of each is in
//! `crates/fd-libdata/NOTICE.md`). The files derived from Microsoft's runtime code are behind
//! the `msvc-signatures` feature, so that a build can leave them out.

/// (file name, family, bytes).
pub const FILES: &[(&str, &str, &[u8])] = &[];
