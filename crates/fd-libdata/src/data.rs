//! The data files, embedded. Their order is the priority order of families that declare the
//! same name.

/// One data file: its path relative to the crate (for diagnostics) and its text.
#[derive(Clone, Copy)]
pub struct Source {
    pub path: &'static str,
    pub text: &'static str,
}

macro_rules! sources {
    ($($path:literal),* $(,)?) => {
        &[$(Source { path: $path, text: include_str!(concat!("../", $path)) }),*]
    };
}

static SOURCES: &[Source] = sources![
    "data/open-decomp/abi-typedefs.txt",
    "data/open-decomp/glibc.txt",
    "data/open-decomp/c.txt",
    "data/open-decomp/posix.txt",
    "data/open-decomp/darwin.txt",
    "data/open-decomp/corefoundation.txt",
    "data/open-decomp/cxx.txt",
    "data/open-decomp/curated.txt",
    "data/open-decomp/crt.txt",
    "data/open-decomp/kernel32.txt",
    "data/open-decomp/user32.txt",
    "data/open-decomp/advapi32.txt",
    "data/open-decomp/ws2_32.txt",
    "data/open-decomp/shell32.txt",
    "data/open-decomp/types-sysv-amd64.txt",
    "data/open-decomp/types-darwin-arm64.txt",
    "data/open-decomp/types-win64.txt",
    "data/open-decomp/constants.txt",
    "data/open-decomp/fp-env-writers.txt",
];

/// Every embedded data file, in priority order.
pub fn sources() -> &'static [Source] {
    SOURCES
}
