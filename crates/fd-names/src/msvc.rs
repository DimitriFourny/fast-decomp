//! MSVC C++ names (`?area@Rect@@QEBAHXZ`), through the `msvc-demangler` crate, and MSVC RTTI
//! type descriptor names (`.?AVWindow@@`).

use msvc_demangler::{DemangleFlags, Name, Operator, ParseResult, Type};

use crate::ident::{abbreviate, from_qualified};
use crate::{Kind, Out};

/// Longest MSVC name parsed, in bytes. `msvc-demangler` recurses once per nesting level
/// (pointer, template, function type) without a limit of its own and uses up to about 530 bytes
/// of stack per input byte (measured, release build: `PEA` repeated 800 times needs 1 MiB): 1 KiB
/// of input stays far below the 2 MiB stack of a worker thread. Longer names stay raw.
const MAX_INPUT: usize = 1024;

/// The full form: as `undname` prints it, without access specifiers and calling conventions.
fn full_flags() -> DemangleFlags {
    DemangleFlags::COMPLETE
        | DemangleFlags::NO_ACCESS_SPECIFIERS
        | DemangleFlags::NO_MS_KEYWORDS
        | DemangleFlags::SPACE_AFTER_COMMA
        | DemangleFlags::HUG_TYPE
}

pub fn demangle(name: &str, out: &mut Out) -> bool {
    out.clear();
    if name.len() > MAX_INPUT {
        return false;
    }
    let Ok(parsed) = msvc_demangler::parse(name) else { return false };
    out.full.push_str(msvc_demangler::serialize(&parsed, full_flags()).trim());
    let short = msvc_demangler::serialize(
        &parsed,
        DemangleFlags::NAME_ONLY | DemangleFlags::NO_MS_KEYWORDS | DemangleFlags::SPACE_AFTER_COMMA,
    );
    let short = short.trim();
    if out.full.is_empty() || short.is_empty() {
        out.clear();
        return false;
    }
    out.kind = kind(&parsed);
    from_qualified(short, &mut out.ident, &mut out.tmp);
    parameters(out, short);
    abbreviate(short, &mut out.short);
    true
}

fn kind(parsed: &ParseResult<'_>) -> Kind {
    let mut kind = match parsed.symbol_type {
        Type::MemberFunction(..) | Type::NonMemberFunction(..) => Kind::FUNCTION,
        _ => Kind::empty(),
    };
    let mut name = &parsed.symbol.name;
    if let Name::Template(inner, _) = name {
        kind |= Kind::TEMPLATE;
        name = inner;
    }
    kind | match name {
        Name::Operator(op) => match op {
            Operator::Ctor => Kind::CTOR,
            Operator::Dtor
            | Operator::ScalarDeletingDtor
            | Operator::VectorDeletingDtor
            | Operator::VBaseDtor => Kind::DTOR,
            Operator::VFTable | Operator::VBTable | Operator::LocalVFTable => Kind::VTABLE,
            Operator::RTTITypeDescriptor(..)
            | Operator::RTTIBaseClassDescriptor(..)
            | Operator::RTTIBaseClassArray
            | Operator::RTTIClassHierarchyDescriptor
            | Operator::RTTIClassCompleteObjectLocator => Kind::TYPEINFO,
            Operator::LocalStaticGuard(_) | Operator::LocalStaticThreadGuard(_) => Kind::GUARD,
            Operator::String => Kind::STRING,
            Operator::Conversion => Kind::OPERATOR | Kind::CONVERSION,
            Operator::VCall => Kind::THUNK,
            Operator::DynamicInitializer
            | Operator::DynamicAtexitDtor
            | Operator::DefaultCtorClosure
            | Operator::CopyCtorClosure
            | Operator::VectorCtorIterator
            | Operator::VectorDtorIterator
            | Operator::VectorVBaseCtorIterator
            | Operator::EHVectorCtorIterator
            | Operator::EHVectorDtorIterator
            | Operator::EHVectorVBaseCtorIterator
            | Operator::VirtualDisplacementMap
            | Operator::LocalVFTableCtorClosure
            | Operator::PlacementDeleteClosure
            | Operator::PlacementArrayDeleteClosure
            | Operator::Typeof => Kind::empty(),
            _ => Kind::OPERATOR,
        },
        _ => Kind::empty(),
    }
}

/// The parameter list of a function: the parenthesised text after the short name in the full
/// form.
fn parameters(out: &mut Out, short: &str) {
    out.params.clear();
    if !out.kind.contains(Kind::FUNCTION) {
        return;
    }
    let Some(at) = out.full.find(short) else { return };
    let rest = &out.full[at + short.len()..];
    if !rest.starts_with('(') {
        return;
    }
    let mut depth = 0;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    out.params.push_str(rest[..=i].trim());
                    let quals = rest[i + 1..].trim();
                    if !quals.is_empty() {
                        out.params.push(' ');
                        out.params.push_str(quals);
                    }
                    return;
                }
            }
            _ => {}
        }
    }
}

/// `.?AVWindow@@` → `Window` (`V` class, `U` struct, `T` union, `W4` enum): demangled as the
/// type of a variable, `?x@@3VWindow@@A`, whose declaration is then cut to the type's name.
/// `V`/`U` and `@`-terminated identifiers ending in `@@` (no template, no back reference, no
/// special name): `Outer::Inner` for `VInner@Outer@@`.
fn plain_type_name(rest: &str) -> Option<String> {
    let body = rest.strip_prefix(['V', 'U'])?.strip_suffix("@@")?;
    let mut parts: Vec<&str> = Vec::new();
    for part in body.split('@') {
        let mut bytes = part.bytes();
        let first = bytes.next()?;
        if !(first == b'_' || first.is_ascii_alphabetic())
            || !bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
        {
            return None;
        }
        parts.push(part);
    }
    parts.reverse();
    Some(parts.join("::"))
}

pub fn type_name(raw: &[u8], out: &mut Out) -> bool {
    out.clear();
    let Some(rest) = raw.strip_prefix(b".?A") else { return false };
    if rest.len() > MAX_INPUT || !rest.iter().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let Ok(rest) = std::str::from_utf8(rest) else { return false };
    // A plain class name (`VWindow@@`, `VInner@Outer@@`): the components, outermost first.
    // `msvc-demangler` refuses some of these (names that end in a digit: `VI2@@`).
    if let Some(text) = plain_type_name(rest) {
        out.full.push_str(&text);
        abbreviate(&text, &mut out.short);
        from_qualified(&text, &mut out.ident, &mut out.tmp);
        return true;
    }
    let mut probe = String::with_capacity(rest.len() + 8);
    probe.push_str("?x@@3");
    probe.push_str(rest);
    probe.push('A');
    let Ok(parsed) = msvc_demangler::parse(&probe) else { return false };
    let text = msvc_demangler::serialize(&parsed, full_flags());
    let text = text.trim();
    let Some(text) = text.strip_suffix(" x") else { return false };
    let text = ["class ", "struct ", "union ", "enum "]
        .iter()
        .find_map(|k| text.strip_prefix(k))
        .unwrap_or(text)
        .trim();
    if text.is_empty() {
        return false;
    }
    out.full.push_str(text);
    abbreviate(text, &mut out.short);
    from_qualified(text, &mut out.ident, &mut out.tmp);
    true
}
