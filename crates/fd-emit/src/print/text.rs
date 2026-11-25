//! Small writers: numbers, C string literals, type names. No `format!` on the printing path.

/// Appends `value` in decimal.
pub(crate) fn dec(out: &mut String, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    // The buffer holds ASCII digits only.
    out.push_str(core::str::from_utf8(&digits[at..]).unwrap_or("0"));
}

/// Appends `value` in lower-case hexadecimal without prefix.
pub(crate) fn hex_digits(out: &mut String, mut value: u64) {
    let mut digits = [0u8; 16];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b"0123456789abcdef"[(value & 15) as usize];
        value >>= 4;
        if value == 0 {
            break;
        }
    }
    out.push_str(core::str::from_utf8(&digits[at..]).unwrap_or("0"));
}

pub(crate) fn hex(out: &mut String, value: u64) {
    out.push_str("0x");
    hex_digits(out, value);
}

/// An unsigned literal: small numbers in decimal, the rest in hexadecimal. `bitwise` asks for
/// hexadecimal from 10 up (masks read better that way).
pub(crate) fn unsigned(out: &mut String, value: u64, bitwise: bool) {
    if value < 10 || (!bitwise && value < 10_000) {
        dec(out, value);
    } else {
        hex(out, value);
    }
}

/// A signed literal in decimal. The most negative 64-bit value has no literal in C.
pub(crate) fn signed(out: &mut String, value: i64) {
    if value == i64::MIN {
        out.push_str("INT64_MIN");
        return;
    }
    // `-2147483648` is the negation of a `long` literal: a 64-bit value where an `int` is
    // meant (`c ? (int32_t)x : -2147483648` would be a `long`).
    if value == i64::from(i32::MIN) {
        out.push_str("INT32_MIN");
        return;
    }
    if value < 0 {
        out.push('-');
    }
    dec(out, value.unsigned_abs());
}

/// Appends `bytes` as a C string literal. Everything outside printable ASCII is an octal escape
/// (three digits, so that a following digit cannot extend it); `?` is escaped so that no
/// trigraph can form.
pub(crate) fn c_string(out: &mut String, bytes: &[u8]) {
    out.push('"');
    for &byte in bytes {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'?' => out.push_str("\\?"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\r' => out.push_str("\\r"),
            0x20..=0x7e => out.push(byte as char),
            _ => {
                out.push('\\');
                out.push((b'0' + (byte >> 6)) as char);
                out.push((b'0' + ((byte >> 3) & 7)) as char);
                out.push((b'0' + (byte & 7)) as char);
            }
        }
    }
    out.push('"');
}

/// A `u"..."` literal of UTF-16LE code units (`bytes`, an odd last byte ignored): printable
/// ASCII as it is (with the escapes of [`c_string`]), every other unit as `\x` and four hex
/// digits, closed and reopened when a hex digit follows (`u"\x00e9" u"t"`), so the literal holds
/// exactly these units.
pub(crate) fn c_wide_string(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push_str("u\"");
    let mut after_hex = false;
    for pair in bytes.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(*pair);
        if after_hex && u8::try_from(unit).is_ok_and(|b| b.is_ascii_hexdigit()) {
            out.push_str("\" u\"");
        }
        after_hex = false;
        match unit {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x3f => out.push_str("\\?"),
            0x0a => out.push_str("\\n"),
            0x09 => out.push_str("\\t"),
            0x0d => out.push_str("\\r"),
            0x20..=0x7e => out.push(unit as u8 as char),
            _ => {
                out.push_str("\\x");
                for shift in [12, 8, 4, 0] {
                    out.push(HEX[usize::from((unit >> shift) & 0xf)] as char);
                }
                after_hex = true;
            }
        }
    }
    out.push('"');
}

/// The standard C width that holds `bits` bits.
pub(crate) fn container(bits: u32) -> u32 {
    match bits {
        0..=8 => 8,
        9..=16 => 16,
        17..=32 => 32,
        33..=64 => 64,
        65..=128 => 128,
        129..=256 => 256,
        _ => 512,
    }
}

/// Whether C has an integer type of exactly `bits` bits in the dialect.
pub(crate) fn is_standard(bits: u32) -> bool {
    matches!(bits, 8 | 16 | 32 | 64 | 128)
}

/// The unsigned C type that holds a value of `bits` bits.
pub(crate) fn unsigned_type(bits: u32) -> &'static str {
    match bits {
        1 => "bool",
        0..=8 => "uint8_t",
        9..=16 => "uint16_t",
        17..=32 => "uint32_t",
        33..=64 => "uint64_t",
        65..=128 => "uint128_t",
        129..=256 => "v256_t",
        _ => "v512_t",
    }
}

/// The signed C type of exactly `bits` bits (a standard width).
pub(crate) fn signed_type(bits: u32) -> &'static str {
    match bits {
        8 => "int8_t",
        16 => "int16_t",
        32 => "int32_t",
        64 => "int64_t",
        _ => "int128_t",
    }
}

pub(crate) fn float_type(bits: u32) -> &'static str {
    if bits == 32 { "float" } else { "double" }
}

/// Whether `name` could be taken for a name the emitter generates, or is a C keyword: such a
/// fact name gets a trailing underscore.
pub(crate) fn is_reserved_name(name: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "auto", "bool", "break", "case", "char", "const", "continue", "default", "do", "double", "else",
        "enum", "extern", "float", "for", "goto", "if", "inline", "int", "long", "register", "restrict",
        "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef", "union", "unsigned",
        "void", "volatile", "while",
    ];
    let numbered = |prefix: char| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
    };
    numbered('v')
        || numbered('a')
        || ["local_", "stack_arg_", "shadow_", "L_", "__", "sub_", "g_"].iter().any(|p| name.starts_with(p))
        || KEYWORDS.contains(&name)
}

/// Whether `name` is a member path: identifiers joined by `.`, each followed by any number of
/// `[index]` (`health`, `pos.x`, `items[2].count`, `m[1][3]`).
pub(crate) fn is_member_path(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|part| {
            let (head, mut rest) = part.split_once('[').map_or((part, ""), |(h, r)| (h, r));
            if !is_identifier(head) {
                return false;
            }
            while !rest.is_empty() {
                let Some((index, after)) = rest.split_once(']') else { return false };
                if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
                    return false;
                }
                rest = match after.strip_prefix('[') {
                    Some(next) => next,
                    None if after.is_empty() => "",
                    None => return false,
                };
            }
            true
        })
}

/// Whether `name` is a C identifier.
pub(crate) fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|first| first == b'_' || first.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_paths() {
        for ok in ["a", "pos.x", "items[2].count", "m[1][3]", "_a.b_c[0]"] {
            assert!(is_member_path(ok), "{ok}");
        }
        for bad in ["", "a.", ".a", "a[]", "a[x]", "a[1]b", "1a", "a b", "a[1"] {
            assert!(!is_member_path(bad), "{bad}");
        }
    }

    #[test]
    fn numbers() {
        let mut out = String::new();
        dec(&mut out, 0);
        out.push(' ');
        dec(&mut out, u64::MAX);
        out.push(' ');
        hex(&mut out, 0);
        out.push(' ');
        hex(&mut out, 0xdead_beef);
        out.push(' ');
        unsigned(&mut out, 9999, false);
        out.push(' ');
        unsigned(&mut out, 10_000, false);
        out.push(' ');
        unsigned(&mut out, 255, true);
        out.push(' ');
        signed(&mut out, -5);
        out.push(' ');
        signed(&mut out, i64::MIN);
        assert_eq!(out, "0 18446744073709551615 0x0 0xdeadbeef 9999 0x2710 0xff -5 INT64_MIN");
    }

    #[test]
    fn strings_escape_everything_c_cares_about() {
        let mut out = String::new();
        c_string(&mut out, b"a\"b\\c\n\t\r\x00\x7f\xff1??/");
        assert_eq!(out, "\"a\\\"b\\\\c\\n\\t\\r\\000\\177\\3771\\?\\?/\"");
    }

    #[test]
    fn names() {
        assert!(is_reserved_name("v12") && is_reserved_name("a1") && is_reserved_name("while"));
        assert!(is_reserved_name("local_18") && is_reserved_name("__trap"));
        assert!(!is_reserved_name("value") && !is_reserved_name("vx") && !is_reserved_name("argc"));
        assert!(is_identifier("_x9") && !is_identifier("9x") && !is_identifier("a-b") && !is_identifier(""));
        assert_eq!(container(9), 16);
        assert_eq!(unsigned_type(1), "bool");
        assert_eq!(unsigned_type(33), "uint64_t");
    }
}
