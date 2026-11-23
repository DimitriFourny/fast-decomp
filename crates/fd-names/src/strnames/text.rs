//! What a constant string a program passes to a function looks like: a source file
//! (`scene/gui/control.cpp`, `D:\a\src\x.cpp`, `../src/node.cc:123`) or the name of a function
//! (`get_minimum_size`, `Control::get_minimum_size`, `void Foo::bar(int) const`,
//! `Foo::bar::<lambda_1>::operator ()`), as `__FILE__`, `__func__`, `__FUNCTION__` and
//! `__PRETTY_FUNCTION__` write them.
//!
//! Both recognisers are strict grammars: a string that is not exactly a path or a name is
//! neither (a message such as `"Check failed"` or `"Condition \"x\" is true."` is no name).

/// Longest string either recogniser accepts, in bytes.
pub const MAX_TEXT: usize = 1024;

/// File extensions of source files: implementation files, then headers.
const IMPLEMENTATION: &[&str] = &["c", "cc", "cp", "cpp", "cxx", "c++", "m", "mm", "cu", "rs", "zig"];
const HEADER: &[&str] = &["h", "hh", "hpp", "hxx", "h++", "inl", "inc", "ipp", "tcc", "tpp"];

/// A source path as a string writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourcePath<'a> {
    /// The path without a leading `./` and without a line suffix.
    pub path: &'a str,
    /// A line written after the path (`file.cc:123`, `file.cpp(123)`).
    pub line: Option<u32>,
    /// An implementation file (`.c`, `.cpp`, …), not a header.
    pub implementation: bool,
}

/// `text` as a source path: path characters only (letters, digits, `_ - . / \ : + ~ @` and
/// inner spaces), ending in a source file extension, optionally followed by `:LINE` or
/// `(LINE)`; the file name before the extension is not empty.
pub fn source_path(text: &str) -> Option<SourcePath<'_>> {
    if text.is_empty() || text.len() > MAX_TEXT || text.starts_with(' ') || text.ends_with(' ') {
        return None;
    }
    let (path, line) = split_line(text);
    let path = path.strip_prefix("./").unwrap_or(path);
    if !path.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-./\\:+~@ ".contains(&b)) {
        return None;
    }
    let dot = path.rfind('.')?;
    let ext = &path[dot + 1..];
    let stem_start = path[..dot].rfind(['/', '\\']).map_or(0, |i| i + 1);
    let stem = &path[stem_start..dot];
    if stem.is_empty() || !stem.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let implementation = IMPLEMENTATION.contains(&ext);
    if !implementation && !HEADER.contains(&ext) {
        return None;
    }
    Some(SourcePath { path, line, implementation })
}

/// `file:123` → (`file`, 123); `file(123)` → (`file`, 123); else (`text`, None).
fn split_line(text: &str) -> (&str, Option<u32>) {
    if let Some(inner) = text.strip_suffix(')')
        && let Some(open) = inner.rfind('(')
        && let Some(line) = parse_line(&inner[open + 1..])
    {
        return (&inner[..open], Some(line));
    }
    if let Some(colon) = text.rfind(':')
        && let Some(line) = parse_line(&text[colon + 1..])
    {
        return (&text[..colon], Some(line));
    }
    (text, None)
}

fn parse_line(digits: &str) -> Option<u32> {
    if digits.is_empty() || digits.len() > 7 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&n| n > 0)
}

/// A function's name as a string writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionText<'a> {
    /// The qualified name (`Foo::bar`, `get_minimum_size`, `Foo<T>::bar`), as written.
    pub qualified: &'a str,
    /// The parameter list and its qualifiers (`(int) const`), when the string has one.
    pub params: Option<&'a str>,
    /// What comes before the name in a signature: specifiers and the return type
    /// (`virtual void`), when the string has them.
    pub ret: Option<&'a str>,
}

impl<'a> FunctionText<'a> {
    /// The last component of the qualified name (`bar` in `Foo::bar`).
    pub fn method(&self) -> &'a str {
        let parts = components(self.qualified);
        parts.last().copied().unwrap_or(self.qualified)
    }

    /// The qualifier of the name (`Foo` in `Foo::bar`, `a::B` in `a::B::f`), if it has one.
    pub fn scope(&self) -> Option<&'a str> {
        let parts = components(self.qualified);
        let last = parts.last()?;
        if parts.len() < 2 {
            return None;
        }
        // The text up to the `::` before the last component.
        let end = last.as_ptr() as usize - self.qualified.as_ptr() as usize;
        self.qualified.get(..end.checked_sub(2)?)
    }
}

/// `text` as a function's name: a qualified name (components joined by `::`: identifiers with
/// optional template arguments, `~X`, `operator…`, lambdas `<lambda_1>` / `{lambda(int)#1}`,
/// anonymous namespaces), optionally a parameter list with qualifiers after it and, only then,
/// specifiers and a return type before it; a trailing gcc ` [with T = …]` is dropped.
pub fn function_text(text: &str) -> Option<FunctionText<'_>> {
    if text.is_empty() || text.len() > MAX_TEXT {
        return None;
    }
    if text.bytes().any(|b| !(0x20..0x7f).contains(&b) || b == b'"' || b == b'\\') {
        return None;
    }
    let text = strip_with_clause(text.trim());
    let (head, params) = match parameter_list(text) {
        Some(open) => (text[..open].trim_end(), Some(text[open..].trim())),
        None => (text, None),
    };
    if let Some(params) = params
        && !valid_params(params)
    {
        return None;
    }
    let (ret, qualified) = split_return(head)?;
    if ret.is_some() && params.is_none() {
        return None;
    }
    if let Some(ret) = ret
        && !valid_return(ret)
    {
        return None;
    }
    if !valid_qualified(qualified) {
        return None;
    }
    let text = FunctionText { qualified, params, ret };
    // A parameter list without a return type is a constructor, destructor or conversion of a
    // class (`Foo::Foo(int)`); an unqualified `f(x)` is an expression (`assert(f(x))`).
    if params.is_some() && ret.is_none() && text.scope().is_none() {
        return None;
    }
    Some(text)
}

/// Without gcc's ` [with T = int; U = char]` or clang's ` [T = int]`.
fn strip_with_clause(text: &str) -> &str {
    if !text.ends_with(']') {
        return text;
    }
    match text.rfind(" [") {
        Some(at) if text[at..].starts_with(" [with ") || text[at..].contains(" = ") => text[..at].trim_end(),
        _ => text,
    }
}

/// Whether `bytes[i..]` starts an `operator` name at a component boundary.
fn operator_at(bytes: &[u8], i: usize) -> bool {
    bytes[i..].starts_with(b"operator")
        && (i == 0 || matches!(bytes[i - 1], b':' | b' '))
        && bytes.get(i + 8).is_none_or(|&b| !(b.is_ascii_alphanumeric() || b == b'_'))
}

/// The length of the operator symbol after `operator` at `bytes[i..]` (spaces before it
/// included: `operator ()`), 0 for a conversion or `new`/`delete`.
fn operator_symbol(bytes: &[u8], mut i: usize) -> usize {
    let start = i;
    while bytes.get(i) == Some(&b' ') {
        i += 1;
    }
    const SYMBOLS: &[&[u8]] = &[
        b"()", b"[]", b"<<=", b">>=", b"<=>", b"->*", b"->", b"&&", b"||", b"++", b"--", b"<<", b">>", b"==",
        b"!=", b"<=", b">=", b"+=", b"-=", b"*=", b"/=", b"%=", b"&=", b"|=", b"^=", b"+", b"-", b"*", b"/",
        b"%", b"&", b"|", b"^", b"~", b"!", b"=", b"<", b">", b",",
    ];
    match SYMBOLS.iter().find(|s| bytes[i..].starts_with(s)) {
        Some(s) => i + s.len() - start,
        None => 0,
    }
}

/// Where the parameter list starts: the last `(` at bracket depth 0 (not an operator's
/// symbol) whose group is followed only by qualifiers.
fn parameter_list(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    let mut last: Option<(usize, usize)> = None;
    let mut open_at = 0;
    while i < bytes.len() {
        if depth == 0 && operator_at(bytes, i) {
            i += 8 + operator_symbol(bytes, i + 8);
            continue;
        }
        match bytes[i] {
            b'(' | b'<' | b'[' | b'{' => {
                if depth == 0 {
                    open_at = i;
                }
                depth += 1;
            }
            b')' | b'>' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
                if depth == 0 && bytes[i] == b')' && bytes[open_at] == b'(' {
                    last = Some((open_at, i));
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    let (open, close) = last?;
    let rest = text[close + 1..].trim();
    let qualifiers_only = rest.split(' ').all(|q| {
        matches!(q, "" | "const" | "volatile" | "&" | "&&" | "noexcept" | "override" | "final" | "restrict")
    });
    // A group with nothing before it is not a parameter list (`(anonymous namespace)::f`).
    (qualifiers_only && open > 0).then_some(open)
}

fn valid_params(params: &str) -> bool {
    params.bytes().all(|b| b.is_ascii_alphanumeric() || b" _:*&<>,()[]{}.=#~-+".contains(&b))
}

fn valid_return(ret: &str) -> bool {
    ret.split(' ').filter(|t| !t.is_empty()).count() <= 8
        && ret.bytes().all(|b| b.is_ascii_alphanumeric() || b" _:*&<>,()[]".contains(&b))
}

/// Splits the text before the parameters into the specifiers and return type, and the
/// qualified name: the last word at bracket depth 0, or from the word with `operator` on.
fn split_return(head: &str) -> Option<(Option<&str>, &str)> {
    let bytes = head.as_bytes();
    let mut depth = 0i32;
    let mut word_start = 0;
    let mut operator_word: Option<usize> = None;
    let mut i = 0;
    while i < bytes.len() {
        if depth == 0 && operator_at(bytes, i) {
            if operator_word.is_none() {
                operator_word = Some(word_start);
            }
            i += 8 + operator_symbol(bytes, i + 8);
            continue;
        }
        match bytes[i] {
            b'(' | b'<' | b'[' | b'{' | b'`' => depth += 1,
            b')' | b'>' | b']' | b'}' | b'\'' => depth -= 1,
            b' ' if depth == 0 && operator_word.is_none() => word_start = i + 1,
            _ => {}
        }
        i += 1;
    }
    let start = operator_word.unwrap_or(word_start);
    let name = head[start..].trim();
    if name.is_empty() {
        return None;
    }
    let ret = head[..start].trim();
    Some(((!ret.is_empty()).then_some(ret), name))
}

/// The components of a qualified name, split at `::` outside brackets.
fn components(name: &str) -> Vec<&str> {
    let bytes = name.as_bytes();
    let mut depth = 0i32;
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if depth == 0 && operator_at(bytes, i) {
            i += 8 + operator_symbol(bytes, i + 8);
            continue;
        }
        match bytes[i] {
            b'(' | b'<' | b'[' | b'{' | b'`' => depth += 1,
            b')' | b'>' | b']' | b'}' | b'\'' => depth -= 1,
            b':' if depth == 0 && bytes.get(i + 1) == Some(&b':') => {
                out.push(&name[start..i]);
                start = i + 2;
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&name[start..]);
    out
}

fn is_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b'$')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

/// Balanced `<…>` (or another bracket pair) holding no quote.
fn balanced(text: &str, open: u8, close: u8) -> bool {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&open) || bytes.last() != Some(&close) {
        return false;
    }
    let mut depth = 0i32;
    for (i, &b) in bytes.iter().enumerate() {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 && i + 1 != bytes.len() {
                return false;
            }
        }
    }
    depth == 0
}

fn valid_component(c: &str) -> bool {
    if c.is_empty() {
        return false;
    }
    if matches!(
        c,
        "(anonymous namespace)"
            | "`anonymous namespace'"
            | "<unnamed>"
            | "{anonymous}"
            | "(anonymous class)"
            | "(anonymous struct)"
            | "(anonymous union)"
            | "(lambda)"
    ) {
        return true;
    }
    // Lambdas: MSVC `<lambda_1>` / `<lambda_0b3f…>`, gcc `{lambda(int)#1}`, clang `<lambda(int)>`.
    if (c.starts_with("<lambda") && c.ends_with('>')) || (c.starts_with("{lambda") && c.ends_with('}')) {
        return true;
    }
    if let Some(rest) = c.strip_prefix("operator") {
        let rest = rest.trim_start();
        let bytes = rest.as_bytes();
        let symbol = operator_symbol(bytes, 0);
        if symbol > 0 {
            let after = rest[symbol..].trim();
            return after.is_empty() || balanced(after, b'<', b'>');
        }
        // `operator new`, `operator delete[]`, conversions `operator int*`.
        return !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b" _:*&<>,[]".contains(&b))
            && rest.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
    }
    // The function a local entity is declared in: `bar(int)` in `Foo::bar(int)::{lambda…}`.
    if let Some(open) = c.find('(')
        && is_identifier(&c[..open])
        && balanced(&c[open..], b'(', b')')
        && valid_params(&c[open..])
    {
        return true;
    }
    let base = c.strip_prefix('~').unwrap_or(c);
    match base.find('<') {
        Some(open) => is_identifier(&base[..open]) && balanced(&base[open..], b'<', b'>'),
        None => is_identifier(base),
    }
}

fn valid_qualified(name: &str) -> bool {
    if name.contains("::::") || name.starts_with("::") || name.ends_with("::") {
        return false;
    }
    components(name).iter().all(|c| valid_component(c.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_paths() {
        let p = source_path("scene/gui/control.cpp").expect("a path");
        assert_eq!((p.path, p.line, p.implementation), ("scene/gui/control.cpp", None, true));
        let p = source_path("./core/templates/vector.h").expect("a path");
        assert_eq!((p.path, p.implementation), ("core/templates/vector.h", false));
        let p = source_path("D:\\a\\OpenTTD\\OpenTTD\\src\\window.cpp").expect("a path");
        assert_eq!(p.path, "D:\\a\\OpenTTD\\OpenTTD\\src\\window.cpp");
        let p = source_path("../src/node.cc:123").expect("a path");
        assert_eq!((p.path, p.line), ("../src/node.cc", Some(123)));
        let p = source_path("src\\x.cpp(77)").expect("a path");
        assert_eq!((p.path, p.line), ("src\\x.cpp", Some(77)));
        assert!(source_path("lapi.c").is_some());
        assert!(source_path("C:\\Program Files\\x\\a.cc").is_some());
        for no in [
            "",
            ".c",
            "/.h",
            "%s.c",
            "a.txt",
            "control",
            "x.cpp ",
            " x.c",
            "file \"x.c\"",
            "a.c:0",
            "a.so",
            "hello world.",
            "x.cpp:",
            "...h",
        ] {
            assert_eq!(source_path(no), None, "{no:?}");
        }
    }

    fn parse(text: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
        function_text(text).map(|f| (f.qualified, f.params, f.ret))
    }

    #[test]
    fn plain_and_qualified_names() {
        assert_eq!(parse("get_combined_minimum_size"), Some(("get_combined_minimum_size", None, None)));
        assert_eq!(parse("Control::get_minimum_size"), Some(("Control::get_minimum_size", None, None)));
        assert_eq!(parse("~Control"), Some(("~Control", None, None)));
        assert_eq!(
            parse("Foo::bar::<lambda_1>::operator ()"),
            Some(("Foo::bar::<lambda_1>::operator ()", None, None))
        );
        assert_eq!(parse("operator()"), Some(("operator()", None, None)));
        assert_eq!(parse("Vector<int>::push_back"), Some(("Vector<int>::push_back", None, None)));
        assert_eq!(
            parse("`anonymous namespace'::helper"),
            Some(("`anonymous namespace'::helper", None, None))
        );
        assert_eq!(
            parse("(anonymous namespace)::helper"),
            Some(("(anonymous namespace)::helper", None, None))
        );
    }

    #[test]
    fn signatures() {
        assert_eq!(parse("void Foo::bar(int) const"), Some(("Foo::bar", Some("(int) const"), Some("void"))));
        assert_eq!(
            parse("virtual Size2 Control::get_minimum_size() const"),
            Some(("Control::get_minimum_size", Some("() const"), Some("virtual Size2")))
        );
        assert_eq!(
            parse("void Vector<T>::push_back(T) [with T = int]"),
            Some(("Vector<T>::push_back", Some("(T)"), Some("void")))
        );
        assert_eq!(parse("int main(int, char**)"), Some(("main", Some("(int, char**)"), Some("int"))));
        assert_eq!(
            parse("bool Foo::operator==(const Foo&) const"),
            Some(("Foo::operator==", Some("(const Foo&) const"), Some("bool")))
        );
        assert_eq!(parse("Foo::operator bool() const"), Some(("Foo::operator bool", Some("() const"), None)));
        assert_eq!(parse("Foo::Foo(int)"), Some(("Foo::Foo", Some("(int)"), None)));
        // clang's lambda.
        assert_eq!(
            parse("auto f(const int *, int)::(anonymous class)::operator()(int) const"),
            Some(("f(const int *, int)::(anonymous class)::operator()", Some("(int) const"), Some("auto")))
        );
        assert_eq!(
            parse("auto f(const int *, int)::(lambda)::operator()(int) const"),
            Some(("f(const int *, int)::(lambda)::operator()", Some("(int) const"), Some("auto")))
        );
        assert_eq!(
            parse("T Vec<double>::get(int) const [T = double]"),
            Some(("Vec<double>::get", Some("(int) const"), Some("T")))
        );
        assert_eq!(
            parse("void __cdecl Foo::bar(int)"),
            Some(("Foo::bar", Some("(int)"), Some("void __cdecl")))
        );
        assert_eq!(
            parse("static void* Memory::alloc_static(size_t, bool)"),
            Some(("Memory::alloc_static", Some("(size_t, bool)"), Some("static void*")))
        );
        assert_eq!(
            parse("Foo::bar(int)::{lambda(int)#1}::operator()(int) const"),
            Some(("Foo::bar(int)::{lambda(int)#1}::operator()", Some("(int) const"), None))
        );
    }

    #[test]
    fn messages_are_no_names() {
        for no in [
            "",
            "Check failed",
            "Condition \"!is_readable_from_caller_thread()\" is true.",
            "x > 0",
            "n >= 0 && n < size",
            "%s: %d",
            "Index p_index = 5 is out of bounds (size() = 3).",
            "ptr != NULL",
            "a::",
            "::a",
            "a b c",
            "Foo::bar(int",
            "1abc",
            "Parameter \"p\" is null.",
            "cannot open file",
            "lua_checkstack(L, 1)",
        ] {
            assert_eq!(function_text(no), None, "{no:?}");
        }
    }

    #[test]
    fn methods_and_scopes() {
        let f = function_text("void a::B<int>::f(int)").expect("a name");
        assert_eq!((f.method(), f.scope()), ("f", Some("a::B<int>")));
        let f = function_text("get_name").expect("a name");
        assert_eq!((f.method(), f.scope()), ("get_name", None));
        let f = function_text("Foo::operator<").expect("a name");
        assert_eq!((f.method(), f.scope()), ("operator<", Some("Foo")));
    }
}
