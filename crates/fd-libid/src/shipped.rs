//! The signature files shipped with the tool, embedded (`data/`; how they were made and what
//! they are derived from: `crates/fd-libdata/NOTICE.md`, `docs/THIRD-PARTY-NOTICES.md`). The
//! files derived from Microsoft's runtime code (`data/msvc/`) are behind the `msvc-signatures`
//! feature, so that a build can leave them out.

/// (file name, family, bytes).
pub const FILES: &[(&str, &str, &[u8])] = &[
    #[cfg(feature = "msvc-signatures")]
    ("msvc-ucrt-19.13.26213", "msvc", include_bytes!("../data/msvc/msvc-ucrt-19.13.26213.libsig")),
    #[cfg(feature = "msvc-signatures")]
    ("msvc-ucrt-19.30.30795", "msvc", include_bytes!("../data/msvc/msvc-ucrt-19.30.30795.libsig")),
    #[cfg(feature = "msvc-signatures")]
    ("msvc-ucrt-19.38.33145", "msvc", include_bytes!("../data/msvc/msvc-ucrt-19.38.33145.libsig")),
    #[cfg(feature = "msvc-signatures")]
    ("msvc-vc-14.29", "msvc", include_bytes!("../data/msvc/msvc-vc-14.29.libsig")),
    #[cfg(feature = "msvc-signatures")]
    ("msvc-vc-14.38", "msvc", include_bytes!("../data/msvc/msvc-vc-14.38.libsig")),
    #[cfg(feature = "msvc-signatures")]
    ("msvc-vc-14.44", "msvc", include_bytes!("../data/msvc/msvc-vc-14.44.libsig")),
    #[cfg(feature = "msvc-signatures")]
    ("msvc-vc-14.50", "msvc", include_bytes!("../data/msvc/msvc-vc-14.50.libsig")),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_files_read() {
        for &(name, family, bytes) in FILES {
            let f = crate::file::SigFile::parse(std::borrow::Cow::Borrowed(bytes))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(f.meta.family, family, "{name}");
            assert!(!f.entries().is_empty(), "{name}");
        }
    }
}
