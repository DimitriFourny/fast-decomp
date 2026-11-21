//! Name evidence for functions that never return when the symbol is not an import: statically
//! linked runtime functions keep their names in unstripped binaries, and Rust mangles the path of
//! its panic entry points into the symbol.

/// Whether `symbol` is the Rust mangling (legacy `_ZN...17h<hash>E` or v0 `_R...`) of the
/// function `path` (`core::panicking::panic_fmt`). A path ending in `::*` accepts any function
/// directly inside that module. Generic instances and closures never match: only the plain
/// function item does.
pub(crate) fn rust_symbol_is(symbol: &str, path: &str) -> bool {
    // Mach-O adds one underscore in front of either scheme.
    let symbol = if symbol.starts_with("__ZN") || symbol.starts_with("__R") {
        symbol.get(1..).unwrap_or(symbol)
    } else {
        symbol
    };
    if let Some(rest) = symbol.strip_prefix("_ZN") {
        legacy_is(rest, path)
    } else if let Some(rest) = symbol.strip_prefix("_R") {
        v0_is(rest, path)
    } else {
        false
    }
}

/// Splits `<decimal length><bytes>` off the front of `text`.
fn length_prefixed(text: &str) -> Option<(&str, &str)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let length: usize = text.get(..digits)?.parse().ok()?;
    let rest = text.get(digits..)?;
    Some((rest.get(..length)?, rest.get(length..)?))
}

fn component_matches(found: &str, expected: &str) -> bool {
    expected == "*" || found == expected
}

/// Legacy: `<len><ident>` per path component, then `17h<16 hex digits>` and `E`.
fn legacy_is(mut rest: &str, path: &str) -> bool {
    for expected in path.split("::") {
        match length_prefixed(rest) {
            Some((found, tail)) if component_matches(found, expected) => rest = tail,
            _ => return false,
        }
    }
    match length_prefixed(rest) {
        Some((hash, tail)) => {
            hash.len() == 17
                && hash.starts_with('h')
                && hash.bytes().skip(1).all(|byte| byte.is_ascii_hexdigit())
                && (tail == "E" || tail.starts_with("E."))
        }
        None => false,
    }
}

/// v0: a function `a::b::c` is `Nv Nt C[s<hash>_]<a> <b> <c>`: one `N<namespace>` per nesting
/// level, outermost first, then the crate root and the identifiers, innermost last. An identifier
/// is `<len>[_]<bytes>`, the `_` present when the bytes start with a digit or `_`.
fn v0_is(mut rest: &str, path: &str) -> bool {
    let depth = path.split("::").count() - 1;
    for level in 0..depth {
        // Modules live in the type namespace, the function itself in the value namespace.
        let tag = if level == 0 { "Nv" } else { "Nt" };
        match rest.strip_prefix(tag) {
            Some(tail) => rest = tail,
            None => return false,
        }
    }
    let Some(tail) = rest.strip_prefix('C') else { return false };
    rest = tail;
    for expected in path.split("::") {
        // An optional disambiguator `s<base 62>_` precedes an identifier (always, for a crate).
        if let Some(tail) = rest.strip_prefix('s') {
            let digits = tail.bytes().take_while(u8::is_ascii_alphanumeric).count();
            match tail.get(digits..).and_then(|tail| tail.strip_prefix('_')) {
                Some(tail) => rest = tail,
                None => return false,
            }
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let Some(length) = rest.get(..digits).and_then(|text| text.parse::<usize>().ok()) else {
            return false;
        };
        let mut body = rest.get(digits..).unwrap_or("");
        if let Some(separated) = body.strip_prefix('_') {
            // The separator is only there when the identifier needs it.
            if separated.starts_with(|first: char| first.is_ascii_digit() || first == '_') {
                body = separated;
            }
        }
        match (body.get(..length), body.get(length..)) {
            (Some(found), Some(tail)) if component_matches(found, expected) => rest = tail,
            _ => return false,
        }
    }
    // Nothing may follow but a vendor suffix (`.llvm.123`).
    rest.is_empty() || rest.starts_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v0_symbols_of_rustc_1_100() {
        // Names as `nm` printed them for a program built with rustc 1.100.
        let cases = [
            ("_RNvNtCs8uuN1nrGffB_4core9panicking9panic_fmt", "core::panicking::panic_fmt"),
            ("_RNvNtCs8uuN1nrGffB_4core9panicking5panic", "core::panicking::panic"),
            ("_RNvNtCs8uuN1nrGffB_4core6option13unwrap_failed", "core::option::unwrap_failed"),
            ("_RNvNtCs3BN1jqgSbDf_5alloc7raw_vec12handle_error", "alloc::raw_vec::handle_error"),
            ("_RNvNtCsh0g7Hz38UNf_3std7process5abort", "std::process::abort"),
            (
                "_RNvNtNtCs8uuN1nrGffB_4core5slice5index16slice_index_fail",
                "core::slice::index::slice_index_fail",
            ),
            (
                "_RNvNtNtCs8uuN1nrGffB_4core9panicking11panic_const23panic_const_div_by_zero",
                "core::panicking::panic_const::*",
            ),
            ("_RNvCs5WqGp7zLRnA_7___rustc17rust_begin_unwind", "__rustc::rust_begin_unwind"),
            ("__RNvNtCs8uuN1nrGffB_4core9panicking9panic_fmt", "core::panicking::panic_fmt"),
            ("_RNvNtCs8uuN1nrGffB_4core9panicking9panic_fmt.llvm.123", "core::panicking::panic_fmt"),
        ];
        for (symbol, path) in cases {
            assert!(rust_symbol_is(symbol, path), "{symbol} is {path}");
        }
        let different = [
            // Another function, a longer path, a generic instance, a closure, a static.
            ("_RNvNtCs8uuN1nrGffB_4core9panicking5panic", "core::panicking::panic_fmt"),
            ("_RNvNtCs8uuN1nrGffB_4core9panicking9panic_fmt", "core::panicking"),
            (
                "_RNvNtNtCs8uuN1nrGffB_4core9panicking11panic_const23panic_const_div_by_zero",
                "core::panicking::*",
            ),
            ("_RINvNtCs8uuN1nrGffB_4core9panicking13assert_failedyyEB4_", "core::panicking::assert_failed"),
            ("_RNCNvNtCsh0g7Hz38UNf_3std5alloc8rust_oom0B5_", "std::alloc::rust_oom"),
            ("_RNvNtCsh0g7Hz38UNf_3std9panicking4HOOKx", "std::panicking::HOOK"),
            ("_RNvNtCs8uuN1nrGffB_4core9panicking", "core::panicking::panic"),
            ("_R", "core::panicking::panic"),
            ("", "core::panicking::panic"),
        ];
        for (symbol, path) in different {
            assert!(!rust_symbol_is(symbol, path), "{symbol} is not {path}");
        }
    }

    #[test]
    fn legacy_symbols() {
        let panic_fmt = "_ZN4core9panicking9panic_fmt17h0123456789abcdefE";
        assert!(rust_symbol_is(panic_fmt, "core::panicking::panic_fmt"));
        assert!(rust_symbol_is(
            "__ZN4core9panicking9panic_fmt17h0123456789abcdefE",
            "core::panicking::panic_fmt"
        ));
        assert!(rust_symbol_is("_ZN3std7process4exit17hfedcba9876543210E", "std::process::exit"));
        assert!(rust_symbol_is(
            "_ZN4core9panicking11panic_const24panic_const_add_overflow17h0123456789abcdefE",
            "core::panicking::panic_const::*"
        ));
        assert!(rust_symbol_is(
            "_ZN4core9panicking5panic17h0123456789abcdefE.llvm.9",
            "core::panicking::panic"
        ));
        for (symbol, path) in [
            (panic_fmt, "core::panicking::panic"),
            (panic_fmt, "core::panicking"),
            ("_ZN4core9panicking9panic_fmtE", "core::panicking::panic_fmt"),
            ("_ZN4core9panicking9panic_fmt17h0123456789abcdeE", "core::panicking::panic_fmt"),
            ("_ZN4core9panicking9panic_fmt17h0123456789abcdefEx", "core::panicking::panic_fmt"),
            (
                "_ZN4core9panicking9panic_fmt28_$u7b$$u7b$closure$u7d$$u7d$17h0123456789abcdefE",
                "core::panicking::panic_fmt",
            ),
            ("_ZN4core9panicking99panic", "core::panicking::panic"),
            ("_ZN", "core"),
        ] {
            assert!(!rust_symbol_is(symbol, path), "{symbol} is not {path}");
        }
    }
}
