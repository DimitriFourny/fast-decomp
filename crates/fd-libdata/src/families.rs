//! Import identity: what the library an import is bound to says about the declarations that may
//! apply, and the loader decorations around a C name.
//!
//! A prototype is a conditional fact ("if this import is that function"). The name alone is weak
//! evidence; where the container binds an import to a library (PE always, Mach-O two-level
//! namespace, ELF through symbol versions), the library must be one that ships the declaration.

use crate::abi::Abi;
use crate::format::Rule;

/// The declarations an import may use, from the library it names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LibClass<'a> {
    /// No library is known: the name selects, in family priority order.
    Any,
    /// A library one rule identifies.
    Rule(Rule),
    /// A Windows system DLL. Its own family is preferred (`crt`: the C runtime families; else
    /// the family named `stem`), then any Windows family: the SDK is one C namespace, and
    /// functions move between system DLLs (kernel32 / kernelbase / API sets) across versions.
    WinSystem { stem: &'a str, crt: bool },
    /// A library the data says nothing about: no declaration applies.
    Unknown,
}

/// An import name without loader decoration, and the ELF symbol version if it had one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct CName<'a> {
    pub name: &'a str,
    pub version: Option<&'a str>,
}

/// Removes what the loader's symbol table adds to a C name: the `__imp_` prefix of a PE import
/// pointer, the `@VERSION` / `@@VERSION` suffix of an ELF symbol, the leading underscore and the
/// `$VARIANT` suffix (`$UNIX2003`, `$INODE64`, `$NOCANCEL`...) of a Mach-O symbol.
pub(crate) fn c_name(abi: Abi, native: &str) -> CName<'_> {
    match abi {
        Abi::Win64 => CName { name: native.strip_prefix("__imp_").unwrap_or(native), version: None },
        Abi::SysV => match native.split_once('@') {
            Some((name, version)) if !name.is_empty() => {
                CName { name, version: Some(version.trim_start_matches('@')) }
            }
            _ => CName { name: native, version: None },
        },
        Abi::DarwinArm64 => {
            let name = native.strip_prefix('_').unwrap_or(native);
            let name = match name.find('$') {
                Some(at) if at > 0 => name.get(..at).unwrap_or(name),
                _ => name,
            };
            CName { name, version: None }
        }
    }
}

/// The class of an ELF symbol version: glibc's and the GNU C++ runtime's version nodes identify
/// their library; any other version node names a library the data does not describe.
pub(crate) fn classify_version(version: &str) -> LibClass<'static> {
    let node = |prefix: &str| version.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('_'));
    if node("GLIBC") {
        LibClass::Rule(Rule::Libc)
    } else if node("GLIBCXX") || node("CXXABI") || node("GCC") {
        LibClass::Rule(Rule::Cxx)
    } else {
        LibClass::Unknown
    }
}

/// The class of `library` as an import names it: a DLL name (any case, with or without a path),
/// an ELF soname or path, a Mach-O install path. `is_system_dll` tells whether a base name is a
/// Windows system DLL the data knows.
pub(crate) fn classify<'a>(abi: Abi, library: &'a str, is_system_dll: impl Fn(&str) -> bool) -> LibClass<'a> {
    match abi {
        Abi::Win64 => {
            let base = library.rsplit(['/', '\\']).next().unwrap_or(library);
            let stem = strip_suffix_ignore_case(base, ".dll")
                .or_else(|| strip_suffix_ignore_case(base, ".drv"))
                .unwrap_or(base);
            if is_windows_crt(stem) {
                LibClass::WinSystem { stem, crt: true }
            } else if WINDOWS_CXX.iter().any(|name| stem.eq_ignore_ascii_case(name)) {
                LibClass::Rule(Rule::Cxx)
            } else if is_system_dll(stem)
                || stem.eq_ignore_ascii_case("kernelbase")
                || stem.eq_ignore_ascii_case("ntdll")
                || starts_with_ignore_case(stem, "api-ms-win-")
                || starts_with_ignore_case(stem, "ext-ms-win-")
            {
                LibClass::WinSystem { stem, crt: false }
            } else {
                LibClass::Unknown
            }
        }
        Abi::SysV => {
            let base = library.rsplit('/').next().unwrap_or(library);
            if is_glibc_soname(base) {
                LibClass::Rule(Rule::Libc)
            } else if matches!(base, "libstdc++.so.6" | "libc++abi.so.1" | "libc++.so.1" | "libgcc_s.so.1") {
                LibClass::Rule(Rule::Cxx)
            } else {
                LibClass::Unknown
            }
        }
        Abi::DarwinArm64 => classify_darwin(library),
    }
}

/// The mingw-w64 and LLVM C++ runtime DLLs.
const WINDOWS_CXX: [&str; 5] = ["libstdc++-6", "libc++", "libc++abi", "libgcc_s_seh-1", "libunwind"];

fn strip_suffix_ignore_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(suffix.len())?;
    let (head, tail) = (text.get(..at)?, text.get(at..)?);
    tail.eq_ignore_ascii_case(suffix).then_some(head)
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    starts_with_ignore_case(text, prefix).then(|| text.get(prefix.len()..)).flatten()
}

/// `ucrtbase`, `msvcrt`, `msvcr<N>`, `vcruntime<N>[_<M>]` (each also with the debug suffix `d`)
/// and the `api-ms-win-crt-*` API sets.
fn is_windows_crt(stem: &str) -> bool {
    if starts_with_ignore_case(stem, "api-ms-win-crt-") {
        return true;
    }
    let release = strip_suffix_ignore_case(stem, "d").unwrap_or(stem);
    [stem, release].into_iter().any(|stem| {
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        stem.eq_ignore_ascii_case("ucrtbase")
            || stem.eq_ignore_ascii_case("msvcrt")
            || strip_prefix_ignore_case(stem, "msvcr").is_some_and(digits)
            || strip_prefix_ignore_case(stem, "vcruntime").is_some_and(|rest| match rest.split_once('_') {
                Some((major, minor)) => digits(major) && digits(minor),
                None => digits(rest),
            })
    })
}

/// glibc's shared objects: `libc.so.6`, `libm.so.6`, the pre-2.34 split libraries and the
/// dynamic loader (which exports `__tls_get_addr`).
fn is_glibc_soname(base: &str) -> bool {
    if base == "ld-linux-x86-64.so.2" {
        return true;
    }
    base.split_once(".so.").is_some_and(|(stem, version)| {
        matches!(stem, "libc" | "libm" | "libpthread" | "libdl" | "librt" | "libutil")
            && !version.is_empty()
            && version.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn classify_darwin(path: &str) -> LibClass<'_> {
    // `(.A | .<digits>)*.dylib`
    let versions_then_dylib = |mut rest: &str, letter_a: bool| loop {
        if rest == ".dylib" {
            return true;
        }
        let Some(tail) = rest.strip_prefix('.') else { return false };
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        rest = if digits > 0 {
            tail.get(digits..).unwrap_or("")
        } else if letter_a && tail.starts_with('A') {
            tail.get(1..).unwrap_or("")
        } else {
            return false;
        };
    };
    let system = |rest: &str| {
        rest == "libSystem.dylib"
            || rest == "libSystem.B.dylib"
            || rest.strip_prefix("system/lib").and_then(|rest| rest.strip_suffix(".dylib")).is_some_and(
                |name| {
                    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                },
            )
    };
    if let Some(rest) = path.strip_prefix("/usr/lib/") {
        if system(rest) {
            return LibClass::Rule(Rule::Libc);
        }
        let cxx = |rest: &str| versions_then_dylib(rest.strip_prefix("abi").unwrap_or(rest), false);
        if rest.strip_prefix("libc++").is_some_and(cxx) {
            return LibClass::Rule(Rule::Cxx);
        }
        if rest.strip_prefix("libobjc").is_some_and(|rest| versions_then_dylib(rest, true)) {
            return LibClass::Rule(Rule::Objc);
        }
        return match rest {
            "swift/libswiftCore.dylib" => LibClass::Rule(Rule::SwiftCore),
            "swift/libswift_Concurrency.dylib" => LibClass::Rule(Rule::SwiftConcurrency),
            _ => LibClass::Unknown,
        };
    }
    if let Some(rest) = path.strip_prefix("/System/Library/Frameworks/CoreFoundation.framework/") {
        let binary = match rest.strip_prefix("Versions/") {
            // `Versions/<one capital letter>/CoreFoundation`
            Some(versioned) => match versioned.as_bytes() {
                [letter, b'/', ..] if letter.is_ascii_uppercase() => versioned.get(2..).unwrap_or(""),
                _ => "",
            },
            None => rest,
        };
        if binary == "CoreFoundation" {
            return LibClass::Rule(Rule::CoreFoundation);
        }
    }
    LibClass::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decorations_are_removed_per_format() {
        let name = |abi, native| c_name(abi, native).name;
        assert_eq!(name(Abi::Win64, "__imp_CreateFileW"), "CreateFileW");
        assert_eq!(name(Abi::Win64, "_exit"), "_exit");
        assert_eq!(name(Abi::Win64, "memcpy@GLIBC_2.14"), "memcpy@GLIBC_2.14");
        assert_eq!(
            c_name(Abi::SysV, "memcpy@GLIBC_2.14"),
            CName { name: "memcpy", version: Some("GLIBC_2.14") }
        );
        assert_eq!(c_name(Abi::SysV, "memcpy@@GLIBC_2.14").version, Some("GLIBC_2.14"));
        assert_eq!(c_name(Abi::SysV, "_exit"), CName { name: "_exit", version: None });
        assert_eq!(name(Abi::SysV, "@odd"), "@odd");
        assert_eq!(name(Abi::DarwinArm64, "_exit"), "exit");
        assert_eq!(name(Abi::DarwinArm64, "__exit"), "_exit");
        assert_eq!(name(Abi::DarwinArm64, "_fopen$UNIX2003"), "fopen");
        assert_eq!(name(Abi::DarwinArm64, "_stat$INODE64"), "stat");
        assert_eq!(name(Abi::DarwinArm64, "$odd"), "$odd");
        assert_eq!(name(Abi::DarwinArm64, ""), "");
    }

    #[test]
    fn symbol_versions_identify_their_library() {
        assert_eq!(classify_version("GLIBC_2.2.5"), LibClass::Rule(Rule::Libc));
        assert_eq!(classify_version("GLIBC_PRIVATE"), LibClass::Rule(Rule::Libc));
        assert_eq!(classify_version("GLIBCXX_3.4"), LibClass::Rule(Rule::Cxx));
        assert_eq!(classify_version("CXXABI_1.3"), LibClass::Rule(Rule::Cxx));
        assert_eq!(classify_version("GCC_3.0"), LibClass::Rule(Rule::Cxx));
        assert_eq!(classify_version("OPENSSL_3.0.0"), LibClass::Unknown);
        assert_eq!(classify_version("GLIBCFOO_1"), LibClass::Unknown);
        assert_eq!(classify_version(""), LibClass::Unknown);
    }

    #[test]
    fn windows_dlls_are_classified_case_insensitively() {
        let families =
            |stem: &str| ["kernel32", "gdi32", "ws2_32"].iter().any(|f| stem.eq_ignore_ascii_case(f));
        let class = |library| classify(Abi::Win64, library, families);
        assert_eq!(class("KERNEL32.dll"), LibClass::WinSystem { stem: "KERNEL32", crt: false });
        assert_eq!(
            class("C:\\Windows\\System32\\gdi32.DLL"),
            LibClass::WinSystem { stem: "gdi32", crt: false }
        );
        assert_eq!(class("ws2_32"), LibClass::WinSystem { stem: "ws2_32", crt: false });
        assert_eq!(class("KernelBase.dll"), LibClass::WinSystem { stem: "KernelBase", crt: false });
        assert_eq!(class("ntdll.dll"), LibClass::WinSystem { stem: "ntdll", crt: false });
        assert!(matches!(class("api-ms-win-core-synch-l1-2-0.dll"), LibClass::WinSystem { crt: false, .. }));
        for crt in [
            "msvcrt.dll",
            "MSVCRT.DLL",
            "ucrtbase.dll",
            "ucrtbased.dll",
            "msvcr120.dll",
            "MSVCR100D.dll",
            "vcruntime140.dll",
            "VCRUNTIME140_1.dll",
            "vcruntime140d.dll",
            "api-ms-win-crt-runtime-l1-1-0.dll",
            "API-MS-WIN-CRT-STDIO-L1-1-0.DLL",
        ] {
            assert!(matches!(class(crt), LibClass::WinSystem { crt: true, .. }), "{crt}");
        }
        assert_eq!(class("libstdc++-6.dll"), LibClass::Rule(Rule::Cxx));
        assert_eq!(class("libgcc_s_seh-1.dll"), LibClass::Rule(Rule::Cxx));
        for unknown in
            ["steam_api64.dll", "msvcp140.dll", "msvcrfoo.dll", "vcruntime.dll", "vcruntime140_.dll", ""]
        {
            assert_eq!(class(unknown), LibClass::Unknown, "{unknown}");
        }
    }

    #[test]
    fn elf_and_macho_libraries_follow_their_patterns() {
        let none = |_: &str| false;
        let sysv = |library| classify(Abi::SysV, library, none);
        assert_eq!(sysv("libc.so.6"), LibClass::Rule(Rule::Libc));
        assert_eq!(sysv("/lib/x86_64-linux-gnu/libm.so.6"), LibClass::Rule(Rule::Libc));
        assert_eq!(sysv("libpthread.so.0"), LibClass::Rule(Rule::Libc));
        assert_eq!(sysv("ld-linux-x86-64.so.2"), LibClass::Rule(Rule::Libc));
        assert_eq!(sysv("libstdc++.so.6"), LibClass::Rule(Rule::Cxx));
        assert_eq!(sysv("libgcc_s.so.1"), LibClass::Rule(Rule::Cxx));
        assert_eq!(sysv("libz.so.1"), LibClass::Unknown);
        assert_eq!(sysv("libc.so"), LibClass::Unknown);
        assert_eq!(sysv("libc.so.x"), LibClass::Unknown);
        assert_eq!(sysv("libcrypto.so.3"), LibClass::Unknown);

        let darwin = |library| classify(Abi::DarwinArm64, library, none);
        assert_eq!(darwin("/usr/lib/libSystem.B.dylib"), LibClass::Rule(Rule::Libc));
        assert_eq!(darwin("/usr/lib/system/libsystem_c.dylib"), LibClass::Rule(Rule::Libc));
        assert_eq!(darwin("/usr/lib/libc++.1.dylib"), LibClass::Rule(Rule::Cxx));
        assert_eq!(darwin("/usr/lib/libc++abi.dylib"), LibClass::Rule(Rule::Cxx));
        assert_eq!(darwin("/usr/lib/libobjc.A.dylib"), LibClass::Rule(Rule::Objc));
        assert_eq!(darwin("/usr/lib/swift/libswiftCore.dylib"), LibClass::Rule(Rule::SwiftCore));
        assert_eq!(
            darwin("/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation"),
            LibClass::Rule(Rule::CoreFoundation)
        );
        assert_eq!(
            darwin("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"),
            LibClass::Rule(Rule::CoreFoundation)
        );
        for unknown in [
            "/usr/lib/libz.1.dylib",
            "/usr/lib/libc++.A.dylib",
            "/usr/lib/system/lib.dylib",
            "/usr/local/lib/libSystem.B.dylib",
            "/System/Library/Frameworks/CoreFoundation.framework/Versions/a/CoreFoundation",
            "/System/Library/Frameworks/Foundation.framework/Versions/C/Foundation",
            "libc.so.6",
        ] {
            assert_eq!(darwin(unknown), LibClass::Unknown, "{unknown}");
        }
    }
}
