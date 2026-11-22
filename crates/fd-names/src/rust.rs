//! Rust names, legacy (`_ZN4core3fmt5write17h<hash>E`) and v0 (`_R…`), through the
//! `rustc-demangle` crate.

use std::fmt::Write as _;

use crate::ident::{abbreviate, from_qualified};
use crate::{Kind, Out};

/// Longest Rust name parsed, in bytes.
const MAX_INPUT: usize = 4096;
/// Longest output kept, in bytes.
const MAX_OUTPUT: usize = 4096;

/// A legacy name ends with its hash component, `17h` and 16 hex digits, then `E` (and maybe a
/// `.llvm.` suffix): what tells it from a C++ name that uses the same nested-name syntax.
pub fn is_legacy(name: &str) -> bool {
    let end = name.find('.').unwrap_or(name.len());
    let Some(body) = name[..end].strip_suffix('E') else { return false };
    body.len() > 19
        && body.is_char_boundary(body.len() - 19)
        && body[body.len() - 19..].starts_with("17h")
        && body[body.len() - 16..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// A writer that refuses to grow past [`MAX_OUTPUT`].
struct Bounded<'a>(&'a mut String);

impl std::fmt::Write for Bounded<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if self.0.len() + s.len() > MAX_OUTPUT {
            return Err(std::fmt::Error);
        }
        self.0.push_str(s);
        Ok(())
    }
}

pub fn demangle(name: &str, out: &mut Out) -> bool {
    out.clear();
    out.tmp.clear();
    if name.len() > MAX_INPUT {
        return false;
    }
    let Ok(d) = rustc_demangle::try_demangle(name) else { return false };
    if write!(Bounded(&mut out.full), "{d}").is_err() || write!(Bounded(&mut out.tmp), "{d:#}").is_err() {
        out.clear();
        return false;
    }
    from_qualified(&out.tmp, &mut out.ident, &mut out.short);
    out.short.clear();
    abbreviate(&out.tmp, &mut out.short);
    // The legacy hash tells instances of one generic function apart.
    if let Some(at) = out.full.rfind("::h")
        && out.full.len() - at == 19
    {
        out.params.push_str(&out.full[at + 2..]);
    }
    out.kind = Kind::empty();
    true
}
