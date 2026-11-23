//! Spelling demangled names as C identifiers (`docs/internals/NAMES.md`, "Identifiers").
//!
//! A qualified name becomes its components joined by `__` (`Rect::area` → `Rect__area`);
//! template arguments, conversion types and qualified paths become their text with every
//! character outside `[A-Za-z0-9_]` replaced (`*` → `ptr`, `&` → `ref`), or, past
//! [`MAX_SPELLED`] characters, `T` and a hash of the text, so that an identifier stays short and
//! the same for the same name in every build.

use std::fmt::Write as _;

/// Longest text spelled out in an identifier (template arguments, types); longer text is hashed.
pub const MAX_SPELLED: usize = 32;

/// FNV-1a, 32 bits: a fixed hash, the same on every machine and in every version.
pub fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Appends `text` with `*` as `ptr`, `&` as `ref`, `-` as `neg`, every other character outside
/// `[A-Za-z0-9_]` as `_`, runs of `_` collapsed and no `_` at either end.
pub fn sanitize(text: &str, out: &mut String) {
    let start = out.len();
    let mut gap = false;
    for c in text.chars() {
        let word = match c {
            '*' => "ptr",
            '&' => "ref",
            '-' => "neg",
            c if c.is_ascii_alphanumeric() => {
                if gap && out.len() > start {
                    out.push('_');
                }
                gap = false;
                out.push(c);
                continue;
            }
            _ => {
                gap = true;
                continue;
            }
        };
        if out.len() > start {
            out.push('_');
        }
        out.push_str(word);
        gap = true;
    }
}

/// Builds one identifier.
pub struct Ident<'a> {
    out: &'a mut String,
}

impl<'a> Ident<'a> {
    pub fn new(out: &'a mut String) -> Ident<'a> {
        out.clear();
        Ident { out }
    }

    /// Starts a new component of a qualified name.
    pub fn component(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with("__") {
            if self.out.ends_with('_') {
                self.out.push('_');
            } else {
                self.out.push_str("__");
            }
        }
    }

    /// A name from the input: kept, characters outside `[A-Za-z0-9_]` as `_`; the leading
    /// underscores of a component after the first are dropped (`std::__cxx11` is
    /// `std__cxx11`, not `std____cxx11`).
    pub fn word(&mut self, text: &str) {
        let text = if self.out.ends_with("__") { text.trim_start_matches('_') } else { text };
        let text = if text.is_empty() { "x" } else { text };
        for b in text.bytes() {
            self.out.push(if is_ident_byte(b) { b as char } else { '_' });
        }
    }

    /// Text that is already an identifier.
    pub fn raw(&mut self, text: &str) {
        self.out.push_str(text);
    }

    pub fn number(&mut self, n: u32) {
        let _ = write!(self.out, "{n}");
    }

    /// Text spelled by [`sanitize`].
    pub fn sanitized(&mut self, text: &str) {
        sanitize(text, self.out);
    }

    /// A type's text: spelled when short, else `T` and its hash; `ok` is false when the text
    /// was cut (then the hash is of what was printed).
    pub fn type_text(&mut self, text: &str, ok: bool) {
        let start = self.out.len();
        sanitize(text, self.out);
        if !ok || self.out.len() - start > MAX_SPELLED {
            self.out.truncate(start);
            let _ = write!(self.out, "T{:08x}", fnv1a(text.as_bytes()));
        } else if self.out.len() == start {
            self.out.push('x');
        }
    }

    /// Template arguments: `_` and their spelling (nothing for an empty list).
    pub fn arguments(&mut self, text: &str, ok: bool) {
        if text.is_empty() {
            return;
        }
        self.out.push('_');
        self.type_text(text, ok);
    }
}

/// Operators by their C++ spelling, longest first, and how an identifier spells them.
const OPERATORS: &[(&str, &str)] = &[
    ("<<=", "shl_assign"),
    (">>=", "shr_assign"),
    ("<=>", "cmp"),
    ("->*", "arrow_star"),
    ("()", "call"),
    ("[]", "index"),
    ("->", "arrow"),
    ("&&", "land"),
    ("||", "lor"),
    ("++", "inc"),
    ("--", "dec"),
    ("<<", "shl"),
    (">>", "shr"),
    ("==", "eq"),
    ("!=", "ne"),
    ("<=", "le"),
    (">=", "ge"),
    ("+=", "add_assign"),
    ("-=", "sub_assign"),
    ("*=", "mul_assign"),
    ("/=", "div_assign"),
    ("%=", "mod_assign"),
    ("&=", "and_assign"),
    ("|=", "or_assign"),
    ("^=", "xor_assign"),
    ("+", "add"),
    ("-", "sub"),
    ("*", "mul"),
    ("/", "div"),
    ("%", "mod"),
    ("&", "and"),
    ("|", "or"),
    ("^", "xor"),
    ("~", "compl"),
    ("!", "not"),
    ("=", "assign"),
    ("<", "lt"),
    (">", "gt"),
    (",", "comma"),
];

/// The identifier of a qualified name given as text (MSVC and Rust names, whose demanglers give
/// text, not a tree): components at bracket depth 0 split at `::`; `operator…`, `~X`,
/// `{{closure}}`, `` `anonymous namespace' `` and `<A as B>` spelled as words; template and
/// generic arguments as in [`Ident::arguments`].
pub fn from_qualified(text: &str, out: &mut String, tmp: &mut String) {
    let mut spell = Ident::new(out);
    for component in split_components(text) {
        let component = component.trim();
        if component.is_empty() {
            continue;
        }
        // Rust generic arguments written as a component (`drop_in_place::<String>`).
        if let Some(args) = component.strip_prefix('<').and_then(|c| c.strip_suffix('>'))
            && !spell.out.is_empty()
            && !args.contains(" as ")
        {
            spell.arguments(args, true);
            continue;
        }
        spell.component();
        spell_component(component, &mut spell, tmp);
    }
    if spell.out.is_empty() {
        spell.out.push('x');
    }
}

/// Template or generic arguments longer than this become `<…>` in a short form.
pub const SHORT_ARGUMENTS: usize = 40;
/// Longest short form, in bytes.
pub const MAX_SHORT: usize = 1024;

/// Appends `text` with every outermost `<…>` group longer than [`SHORT_ARGUMENTS`] replaced by
/// `<…>`, cut at [`MAX_SHORT`] bytes (the short form of a name a demangler gives as text).
pub fn abbreviate(text: &str, out: &mut String) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if out.len() >= MAX_SHORT {
            out.push('\u{2026}');
            return;
        }
        if text[i..].starts_with("operator") {
            let rest = &text[i + 8..];
            if let Some(&(op, _)) = OPERATORS.iter().find(|(op, _)| rest.starts_with(op)) {
                out.push_str(&text[i..i + 8 + op.len()]);
                i += 8 + op.len();
                continue;
            }
        }
        if bytes[i] == b'<' {
            let mut depth = 0;
            let mut end = None;
            for (j, &b) in bytes.iter().enumerate().skip(i) {
                match b {
                    b'<' => depth += 1,
                    b'>' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(end) = end
                && end - i > SHORT_ARGUMENTS
            {
                out.push_str("<\u{2026}>");
                i = end + 1;
                continue;
            }
        }
        let c = text[i..].chars().next().unwrap_or(' ');
        out.push(c);
        i += c.len_utf8();
    }
}

/// The text split at `::` outside brackets and quotes.
fn split_components(text: &str) -> impl Iterator<Item = &str> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut quote = false;
    let mut start = 0;
    let mut i = 0;
    let mut parts = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        // `operator<` and friends: the operator's characters are not brackets.
        if depth == 0 && !quote && bytes[i..].starts_with(b"operator") {
            let rest = &bytes[i + 8..];
            if let Some(&(op, _)) = OPERATORS.iter().find(|(op, _)| rest.starts_with(op.as_bytes())) {
                i += 8 + op.len();
                continue;
            }
        }
        match b {
            b'`' => quote = true,
            b'\'' => quote = false,
            b'<' | b'(' | b'[' | b'{' if !quote => depth += 1,
            b'>' | b')' | b']' | b'}' if !quote => depth -= 1,
            b':' if depth == 0 && !quote && bytes.get(i + 1) == Some(&b':') => {
                parts.push(&text[start..i]);
                start = i + 2;
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&text[start..]);
    parts.into_iter()
}

fn spell_component(component: &str, spell: &mut Ident<'_>, tmp: &mut String) {
    if let Some(rest) = component.strip_prefix("operator") {
        let rest = rest.trim_start();
        if let Some(&(op, name)) = OPERATORS.iter().find(|(op, _)| rest.starts_with(op)) {
            spell.raw("operator_");
            spell.raw(name);
            let args = rest[op.len()..].trim();
            if let Some(args) = args.strip_prefix('<').and_then(|a| a.strip_suffix('>')) {
                spell.arguments(args.trim(), true);
            }
            return;
        }
        if !rest.is_empty() && !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            spell.raw("operator_");
            spell.type_text(rest, true);
            return;
        }
        if !rest.is_empty() {
            spell.raw("operator_");
            spell.type_text(rest, true);
            return;
        }
    }
    if component.starts_with('~') {
        spell.raw("dtor");
        return;
    }
    match component {
        "{{closure}}" => return spell.raw("closure"),
        "{{constant}}" => return spell.raw("constant"),
        "`anonymous namespace'" => return spell.raw("anon"),
        _ => {}
    }
    // MSVC special names: `` `vftable' ``, `` `scalar deleting destructor' ``.
    if let Some(inner) = component.strip_prefix('`').and_then(|c| c.strip_suffix('\'')) {
        spell.sanitized(inner);
        return;
    }
    if let Some(inner) = component.strip_prefix('<').and_then(|c| c.strip_suffix('>')) {
        // A qualified path: `<A as B>`.
        tmp.clear();
        tmp.push_str(inner);
        spell.type_text(tmp, true);
        return;
    }
    match component.find(['<', '(', '[', '{', '`']) {
        Some(open) if open > 0 => {
            spell.word(component[..open].trim());
            let close = component.rfind(['>', ')', ']', '}', '\'']).unwrap_or(component.len());
            let args = component.get(open + 1..close.max(open + 1)).unwrap_or("").trim();
            spell.arguments(args, true);
        }
        Some(_) => spell.type_text(component, true),
        None => spell.word(component),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_text() {
        let mut out = String::new();
        sanitize("char const*", &mut out);
        assert_eq!(out, "char_const_ptr");
        out.clear();
        sanitize("std::pair<int, int>&&", &mut out);
        assert_eq!(out, "std_pair_int_int_ref_ref");
        out.clear();
        sanitize("  (x)  ", &mut out);
        assert_eq!(out, "x");
    }

    #[test]
    fn hashes_are_fixed() {
        assert_eq!(fnv1a(b""), 0x811c_9dc5);
        assert_eq!(fnv1a(b"a"), 0xe40c_292c);
    }

    #[test]
    fn qualified_text() {
        let mut out = String::new();
        let mut tmp = String::new();
        let mut check = |text: &str, expected: &str| {
            from_qualified(text, &mut out, &mut tmp);
            assert_eq!(out, expected, "{text}");
        };
        check("Rect::area", "Rect__area");
        check("Window::~Window", "Window__dtor");
        check("Vec::operator[]", "Vec__operator_index");
        check("std::operator<<<char>", "std__operator_shl_char");
        check("A::operator<", "A__operator_lt");
        check("A::operator int", "A__operator_int");
        check("`anonymous namespace'::f", "anon__f");
        check("std::rt::lang_start::{{closure}}", "std__rt__lang_start__closure");
        check("<i32 as core::fmt::Display>::fmt", "i32_as_core_fmt_Display__fmt");
        check(
            "core::ptr::drop_in_place::<alloc::string::String>",
            "core__ptr__drop_in_place_alloc_string_String",
        );
        check(
            "std::vector<int,std::allocator<int> >::push_back",
            "std__vector_int_std_allocator_int__push_back",
        );
        // Long arguments are hashed (FNV-1a of their text).
        let args = "std::basic_string<char, std::char_traits<char> >";
        check(&format!("std::map<{args}>::find"), &format!("std__map_T{:08x}__find", fnv1a(args.as_bytes())));
        check("Pool<int>::Get", "Pool_int__Get");
    }

    #[test]
    fn abbreviated_text() {
        let mut out = String::new();
        abbreviate("r::total::<r::Rect>", &mut out);
        assert_eq!(out, "r::total::<r::Rect>");
        out.clear();
        let long = format!("Pool<{}>::Get", "x".repeat(50));
        abbreviate(&long, &mut out);
        assert_eq!(out, "Pool<\u{2026}>::Get");
        out.clear();
        abbreviate("std::operator<<<char>", &mut out);
        assert_eq!(out, "std::operator<<<char>");
        out.clear();
        abbreviate(&"a::".repeat(1000), &mut out);
        assert!(out.len() <= MAX_SHORT + 3 && out.ends_with('\u{2026}'));
    }
}
