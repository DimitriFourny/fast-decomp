//! The reader of the `types.h` dialect and of the C in records (`sig`, `type`): C declarations
//! (structures, unions, enums, typedefs, pointers, arrays, function types) with two additions
//! for what a reverse engineer knows: a member's offset (`int32_t health @ 0x10;`) and a
//! structure's size (`struct Player @size(0x240) { ... };`); and `@flags` on an enum whose
//! values combine (`A | B`). C++ conveniences: `class` for `struct`, qualified tags
//! (`struct Godot::Node`), references (`T &` is a pointer), qualified function names in a `sig`.
//!
//! A declaration that cannot be read is reported with its location and skipped (to the next
//! `;` outside braces); the rest of the file still applies. Bounds: nesting depth
//! [`MAX_NESTING`], array lengths and offsets below 2^32, constant expressions checked for
//! overflow.

use super::lex::{Loc, Tok, Token, lex};
use super::{Origin, RecordId, Signature, Type, TypeId, TypeStore};

/// Deepest nesting of declarators, records and expressions.
pub const MAX_NESTING: u32 = 32;
/// Largest offset, size or array length accepted (bytes or elements).
pub const MAX_EXTENT: u128 = u32::MAX as u128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warning,
    Note,
}

/// One finding of the reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CProblem {
    pub level: Level,
    pub loc: Loc,
    pub message: String,
}

type PResult<T> = Result<T, (Loc, String)>;

/// A parameter list: (name, type) in order.
type Params = Vec<(Option<String>, TypeId)>;

/// Words that are no type and no name: storage classes, qualifiers, calling conventions.
const IGNORED_WORDS: &[&str] = &[
    "static",
    "extern",
    "inline",
    "__inline",
    "__inline__",
    "register",
    "auto",
    "_Thread_local",
    "thread_local",
    "volatile",
    "__volatile__",
    "restrict",
    "__restrict",
    "__restrict__",
    "__cdecl",
    "__stdcall",
    "__fastcall",
    "__thiscall",
    "__vectorcall",
    "__ptr64",
    "__ptr32",
    "__unaligned",
    "__w64",
    "virtual",
    "constexpr",
    "mutable",
    "WINAPI",
    "CALLBACK",
    "APIENTRY",
];

/// The words of C's built-in type names.
const BASE_WORDS: &[&str] = &[
    "void", "char", "short", "int", "long", "float", "double", "signed", "unsigned", "_Bool", "bool",
    "__int128",
];

struct Specifiers {
    ty: TypeId,
    is_const: bool,
    typedef: bool,
}

/// What a declarator derives from its base type, innermost (closest to the base) first.
enum Derive {
    /// The pointee is const.
    Pointer(bool),
    Array(Option<u64>),
    Function(Vec<(Option<String>, TypeId)>, bool),
}

struct Declarator {
    name: Option<(String, Loc)>,
    derives: Vec<Derive>,
}

struct Attributes {
    packed: bool,
    aligned: Option<u32>,
    flags: bool,
}

pub(crate) struct Parser<'a> {
    toks: &'a [Token<'a>],
    at: usize,
    pub(crate) store: &'a mut TypeStore,
    pub(crate) problems: Vec<CProblem>,
    depth: u32,
    end: Loc,
}

impl<'a> Parser<'a> {
    fn new(toks: &'a [Token<'a>], store: &'a mut TypeStore) -> Parser<'a> {
        let end = toks.last().map_or(Loc { line: 1, column: 1 }, |t| t.loc);
        Parser { toks, at: 0, store, problems: Vec::new(), depth: 0, end }
    }

    fn loc(&self) -> Loc {
        self.toks.get(self.at).map_or(self.end, |t| t.loc)
    }

    fn peek(&self) -> Option<&Tok<'a>> {
        self.toks.get(self.at).map(|t| &t.tok)
    }

    fn peek_at(&self, n: usize) -> Option<&Tok<'a>> {
        self.toks.get(self.at + n).map(|t| &t.tok)
    }

    fn is_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Some(Tok::Punct(q)) if *q == p)
    }

    fn is_word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(s)) if *s == w)
    }

    fn eat_punct(&mut self, p: &str) -> bool {
        if self.is_punct(p) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn eat_word(&mut self, w: &str) -> bool {
        if self.is_word(w) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, p: &str, what: &str) -> PResult<()> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            Err((self.loc(), format!("expected `{p}` {what}{}", self.found())))
        }
    }

    /// `, found X` for messages.
    fn found(&self) -> String {
        match self.peek() {
            None => ", found the end of the text".to_string(),
            Some(Tok::Ident(s)) => format!(", found `{s}`"),
            Some(Tok::Int(v)) => format!(", found `{v}`"),
            Some(Tok::Punct(p)) => format!(", found `{p}`"),
            Some(Tok::Other(o)) => format!(", found `{o}`"),
            Some(Tok::Directive(_)) => ", found a preprocessor line".to_string(),
        }
    }

    fn enter(&mut self) -> PResult<()> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err((self.loc(), format!("nested more than {MAX_NESTING} levels deep")));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn problem(&mut self, level: Level, loc: Loc, message: impl Into<String>) {
        self.problems.push(CProblem { level, loc, message: message.into() });
    }

    /// Skips to the end of the declaration that failed: past the next `;` outside braces (or a
    /// `}` that closes the braces the declaration opened, then its `;`).
    fn recover(&mut self) {
        let mut depth = 0i32;
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Punct("{") => depth += 1,
                Tok::Punct("}") => {
                    depth -= 1;
                    if depth < 0 {
                        self.at += 1;
                        self.eat_punct(";");
                        return;
                    }
                }
                Tok::Punct(";") if depth <= 0 => {
                    self.at += 1;
                    return;
                }
                Tok::Directive(_) if depth <= 0 => return,
                _ => {}
            }
            self.at += 1;
        }
    }

    // ---- top level ----

    fn file(&mut self) {
        while let Some(tok) = self.peek().cloned() {
            if let Tok::Directive(text) = tok {
                let loc = self.loc();
                self.at += 1;
                if !(text.starts_with("#pragma once")
                    || text.starts_with("#ifndef")
                    || text.starts_with("#endif")
                    || text.starts_with("#define") && text.split_whitespace().count() == 2)
                {
                    self.problem(
                        Level::Warning,
                        loc,
                        "preprocessor lines are not read (types.h is not preprocessed): ignored",
                    );
                }
                continue;
            }
            if self.eat_punct(";") {
                continue;
            }
            self.depth = 0;
            let start = self.at;
            if let Err((loc, message)) = self.declaration() {
                self.problem(Level::Error, loc, message);
                // Skip the whole declaration, counting its braces from its start.
                self.at = start;
                self.recover();
                if self.at == start {
                    self.at += 1;
                }
            }
        }
    }

    fn declaration(&mut self) -> PResult<()> {
        let start = self.loc();
        let spec = self.specifiers(true)?;
        if self.eat_punct(";") {
            return Ok(());
        }
        loop {
            let decl = self.declarator(false)?;
            let ty = self.apply(spec.ty, spec.is_const, decl.derives);
            let Some((name, loc)) = decl.name else {
                return Err((self.loc(), "expected a name in the declaration".to_string()));
            };
            if spec.typedef {
                self.name_anonymous(spec.ty, &name);
                if name.contains("::") {
                    return Err((loc, format!("a typedef name is one identifier, not `{name}`")));
                }
                if super::reserved_type_name(&name) {
                    return Err((
                        loc,
                        format!("`{name}` is a name the decompiled text uses itself: choose another"),
                    ));
                }
                self.store.add_typedef(&name, ty, loc).map_err(|m| (loc, m))?;
            } else if matches!(self.store.get(ty), Type::Function { .. }) {
                self.problem(
                    Level::Warning,
                    loc,
                    format!("the prototype of `{name}` is not used: give a function its signature with a `sig` record (fast-decomp annotate BIN func ADDRESS --sig ...)"),
                );
            } else {
                self.problem(
                    Level::Warning,
                    loc,
                    format!(
                        "the variable `{name}` is not used: name and type a global with a `global` record"
                    ),
                );
            }
            if self.eat_punct(",") {
                continue;
            }
            if self.eat_punct("=") {
                return Err((self.loc(), "initializers are not part of types.h".to_string()));
            }
            return self.expect(
                ";",
                &format!("after the declaration that starts at {}:{}", start.line, start.column),
            );
        }
    }

    /// `typedef struct { ... } Vec3;`: the anonymous record (or enum) takes the typedef's
    /// name, which the declarations then use as its tag.
    fn name_anonymous(&mut self, ty: TypeId, name: &str) {
        match self.store.get(ty).clone() {
            Type::Record(r)
                if self.store.record(r).name.is_empty() && self.store.record_by_name(name).is_none() =>
            {
                self.store.record_mut(r).name = name.to_string();
                self.store.register_record_name(name, r);
            }
            Type::Enum(e)
                if self.store.enumeration(e).name.is_empty() && self.store.enum_by_name(name).is_none() =>
            {
                self.store.enum_mut(e).name = name.to_string();
                self.store.register_enum_name(name, e);
            }
            _ => {}
        }
    }

    // ---- specifiers ----

    fn attributes(&mut self, attrs: &mut Attributes) -> PResult<()> {
        loop {
            if self.is_word("__attribute__") || self.is_word("__attribute") {
                self.at += 1;
                let open = self.loc();
                self.expect("(", "after __attribute__")?;
                let mut depth = 1;
                while depth > 0 {
                    match self.peek() {
                        None => return Err((open, "this __attribute__ is not closed".to_string())),
                        Some(Tok::Punct("(")) => depth += 1,
                        Some(Tok::Punct(")")) => depth -= 1,
                        Some(Tok::Ident(w)) => match w.trim_matches('_') {
                            "packed" => attrs.packed = true,
                            "flag_enum" => attrs.flags = true,
                            "aligned" => {
                                if let (Some(Tok::Punct("(")), Some(Tok::Int(n))) =
                                    (self.peek_at(1), self.peek_at(2))
                                {
                                    attrs.aligned = u32::try_from(*n).ok().filter(|n| n.is_power_of_two());
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                    self.at += 1;
                }
            } else if self.is_word("__declspec") || self.is_word("alignas") || self.is_word("_Alignas") {
                let word = self.is_word("__declspec");
                self.at += 1;
                self.expect("(", "")?;
                if !word && let Some(Tok::Int(n)) = self.peek() {
                    attrs.aligned = u32::try_from(*n).ok().filter(|n| n.is_power_of_two());
                }
                let mut depth = 1;
                while depth > 0 {
                    match self.peek() {
                        None => return Err((self.loc(), "unclosed parenthesis".to_string())),
                        Some(Tok::Punct("(")) => depth += 1,
                        Some(Tok::Punct(")")) => depth -= 1,
                        Some(Tok::Ident(w)) if *w == "align" => {
                            if let (Some(Tok::Punct("(")), Some(Tok::Int(n))) =
                                (self.peek_at(1), self.peek_at(2))
                            {
                                attrs.aligned = u32::try_from(*n).ok().filter(|n| n.is_power_of_two());
                            }
                        }
                        _ => {}
                    }
                    self.at += 1;
                }
            } else {
                return Ok(());
            }
        }
    }

    /// Declaration specifiers: the base type, `const`, `typedef`.
    fn specifiers(&mut self, allow_typedef: bool) -> PResult<Specifiers> {
        let start = self.loc();
        let mut words: Vec<String> = Vec::new();
        let mut ty: Option<TypeId> = None;
        let mut is_const = false;
        let mut typedef = false;
        let mut attrs = Attributes { packed: false, aligned: None, flags: false };
        loop {
            self.attributes(&mut attrs)?;
            let Some(Tok::Ident(w)) = self.peek().cloned() else { break };
            if w == "const" || w == "__const" {
                is_const = true;
                self.at += 1;
            } else if w == "typedef" {
                if !allow_typedef {
                    return Err((self.loc(), "`typedef` is not allowed here".to_string()));
                }
                typedef = true;
                self.at += 1;
            } else if IGNORED_WORDS.contains(&w) || w == "typename" {
                self.at += 1;
            } else if BASE_WORDS.contains(&w) {
                if ty.is_some() {
                    return Err((self.loc(), format!("`{w}` after a complete type")));
                }
                words.push(w.to_string());
                self.at += 1;
            } else if matches!(w, "struct" | "union" | "class") {
                if ty.is_some() || !words.is_empty() {
                    return Err((self.loc(), format!("`{w}` after a type")));
                }
                self.at += 1;
                ty = Some(self.record_specifier(w == "union")?);
            } else if w == "enum" {
                if ty.is_some() || !words.is_empty() {
                    return Err((self.loc(), "`enum` after a type".to_string()));
                }
                self.at += 1;
                ty = Some(self.enum_specifier()?);
            } else if ty.is_none()
                && words.is_empty()
                && let Some(named) = self.store.named(w)
            {
                ty = Some(named);
                self.at += 1;
            } else {
                break;
            }
        }
        if !words.is_empty() {
            ty = Some(self.base_type(&words, start)?);
        }
        let Some(ty) = ty else {
            return Err(match self.peek() {
                Some(Tok::Ident(w)) => (
                    self.loc(),
                    format!(
                        "unknown type `{w}`: declare it in types.h (struct, union, enum or typedef) or use a built-in name such as int32_t"
                    ),
                ),
                _ => (self.loc(), format!("expected a type{}", self.found())),
            });
        };
        Ok(Specifiers { ty, is_const, typedef })
    }

    /// `unsigned long int` and the like, by their words in any order.
    fn base_type(&mut self, words: &[String], loc: Loc) -> PResult<TypeId> {
        let count = |w: &str| words.iter().filter(|x| *x == w).count();
        let (signed, unsigned) = (count("signed"), count("unsigned"));
        let longs = count("long");
        let kind = ["void", "char", "short", "int", "float", "double", "_Bool", "bool", "__int128"]
            .into_iter()
            .filter(|k| count(k) > 0)
            .collect::<Vec<_>>();
        let bad = || (loc, format!("`{}` is not a C type", words.join(" ")));
        if signed + unsigned > 1 || kind.iter().any(|k| count(k) > 1) || longs > 2 {
            return Err(bad());
        }
        let name = match (kind.as_slice(), longs, count("short")) {
            (["void"], 0, 0) if signed + unsigned == 0 => "void",
            (["_Bool"] | ["bool"], 0, 0) if signed + unsigned == 0 => "bool",
            (["float"], 0, 0) if signed + unsigned == 0 => "float",
            (["double"], 0, 0) if signed + unsigned == 0 => "double",
            (["double"], 1, 0) if signed + unsigned == 0 => "long double",
            (["char"], 0, 0) => match (signed, unsigned) {
                (1, _) => "signed char",
                (_, 1) => "unsigned char",
                _ => "char",
            },
            (["__int128"], 0, 0) => {
                if unsigned == 1 {
                    "unsigned __int128"
                } else {
                    "__int128"
                }
            }
            ([] | ["int"], 0, 1) | (["short"] | ["short", "int"] | ["int", "short"], 0, _) => {
                if unsigned == 1 { "unsigned short" } else { "short" }
            }
            ([] | ["int"], 0, 0) => {
                if unsigned == 1 {
                    "unsigned int"
                } else {
                    "int"
                }
            }
            ([] | ["int"], 1, 0) => {
                if unsigned == 1 {
                    "unsigned long"
                } else {
                    "long"
                }
            }
            ([] | ["int"], 2, 0) => {
                if unsigned == 1 {
                    "unsigned long long"
                } else {
                    "long long"
                }
            }
            _ => return Err(bad()),
        };
        self.store.named(name).ok_or_else(bad)
    }

    /// A tag: an identifier, or a C++-qualified name (`Godot::Node`).
    fn tag(&mut self) -> Option<(String, Loc)> {
        let loc = self.loc();
        let Some(Tok::Ident(first)) = self.peek().cloned() else { return None };
        self.at += 1;
        let mut name = first.to_string();
        while self.is_punct("::") {
            match self.peek_at(1) {
                Some(Tok::Ident(next)) => {
                    name.push_str("::");
                    name.push_str(next);
                    self.at += 2;
                }
                _ => break,
            }
        }
        Some((name, loc))
    }

    fn record_specifier(&mut self, is_union: bool) -> PResult<TypeId> {
        self.enter()?;
        let start = self.loc();
        let mut attrs = Attributes { packed: false, aligned: None, flags: false };
        self.attributes(&mut attrs)?;
        let tag = self.tag();
        let mut size = None;
        if self.is_punct("@") {
            self.at += 1;
            let loc = self.loc();
            if !self.eat_word("size") {
                return Err((
                    loc,
                    "expected `size` after `@` (`struct Player @size(0x240) { ... }`)".to_string(),
                ));
            }
            self.expect("(", "after @size")?;
            size = Some(self.extent("a structure size")?);
            self.expect(")", "after the size")?;
        }
        self.attributes(&mut attrs)?;
        if self.is_punct(":") {
            return Err((
                self.loc(),
                "base classes are not part of types.h: declare the base as the first member (`struct Base base;`), or name the struct like the class of the class model, whose bases it gets".to_string(),
            ));
        }
        let kind = if is_union { "union" } else { "struct" };
        let id = match &tag {
            Some((name, loc)) => {
                if super::reserved_type_name(name) {
                    return Err((
                        *loc,
                        format!("`{name}` is a name the decompiled text uses itself: choose another"),
                    ));
                }
                let id = self.store.record_named(name, is_union, *loc);
                if self.store.record(id).is_union != is_union {
                    let other = if is_union { "struct" } else { "union" };
                    return Err((*loc, format!("`{name}` is a {other}, not a {kind}")));
                }
                id
            }
            None => {
                if !self.is_punct("{") {
                    return Err((
                        self.loc(),
                        format!("expected a name or `{{` after `{kind}`{}", self.found()),
                    ));
                }
                self.store.new_record("", is_union, start)
            }
        };
        if self.is_punct("{") {
            let open = self.loc();
            if let Some(defined) = self.store.record(id).defined {
                return Err((
                    open,
                    format!(
                        "{kind} {} is already defined at line {}: one definition per type",
                        self.store.record(id).name,
                        defined.line
                    ),
                ));
            }
            self.at += 1;
            // Defined before its members are read: a member may point to its own record.
            self.store.record_mut(id).defined = Some(tag.as_ref().map_or(start, |t| t.1));
            let mut members = Vec::new();
            while !self.eat_punct("}") {
                if self.peek().is_none() {
                    return Err((open, format!("this {kind} is not closed (a `}}` is missing)")));
                }
                if let Some(Tok::Directive(_)) = self.peek() {
                    return Err((
                        self.loc(),
                        "preprocessor lines inside a declaration are not read".to_string(),
                    ));
                }
                if self.eat_punct(";") {
                    continue;
                }
                self.member(&mut members)?;
            }
            self.attributes(&mut attrs)?;
            let record = self.store.record_mut(id);
            record.members = members;
            record.declared_size = size;
            record.packed = attrs.packed;
            record.aligned = attrs.aligned;
        } else if size.is_some() {
            return Err((
                self.loc(),
                "`@size` goes with a definition: `struct Player @size(0x240) { ... };`".to_string(),
            ));
        }
        self.leave();
        Ok(self.store.intern(Type::Record(id)))
    }

    fn member(&mut self, members: &mut Vec<super::Member>) -> PResult<()> {
        let loc = self.loc();
        let spec = self.specifiers(false)?;
        // An anonymous structure or union (`union { ... };`, `union { ... } @ 0x10;`): its
        // members belong to the enclosing record.
        let anonymous = self.is_punct(";") || self.is_punct("@");
        if anonymous {
            let explicit = if self.eat_punct("@") { Some(self.extent("an offset")?) } else { None };
            self.expect(";", "after the anonymous member")?;
            if let Type::Record(r) = self.store.get(spec.ty).clone()
                && self.store.record(r).name.is_empty()
            {
                members.push(super::Member {
                    name: None,
                    ty: spec.ty,
                    offset: 0,
                    explicit,
                    origin: Origin::Header(loc),
                    comment: None,
                });
                return Ok(());
            }
            return Err((
                loc,
                "a member without a name (only an anonymous struct or union may have none)".to_string(),
            ));
        }
        loop {
            let decl = self.declarator(false)?;
            let ty = self.apply(spec.ty, spec.is_const, decl.derives);
            let Some((name, name_loc)) = decl.name else {
                return Err((self.loc(), "expected a member name".to_string()));
            };
            if name.contains("::") {
                return Err((name_loc, format!("a member name is one identifier, not `{name}`")));
            }
            if self.is_punct(":") {
                return Err((
                    self.loc(),
                    "bit-fields are not supported: declare the whole storage unit (`uint32_t flags;`) and name its bits in a comment".to_string(),
                ));
            }
            let mut explicit = None;
            if self.eat_punct("@") {
                explicit = Some(self.extent("an offset")?);
            }
            if matches!(self.store.get(self.store.strip(ty)), Type::Function { .. }) {
                return Err((
                    name_loc,
                    format!("`{name}` is a function: a member can be a pointer to one (`(*{name})(...)`)"),
                ));
            }
            members.push(super::Member {
                name: Some(name),
                ty,
                offset: 0,
                explicit,
                origin: Origin::Header(name_loc),
                comment: None,
            });
            if self.eat_punct(",") {
                continue;
            }
            return self.expect(";", "after the member");
        }
    }

    fn enum_specifier(&mut self) -> PResult<TypeId> {
        let mut attrs = Attributes { packed: false, aligned: None, flags: false };
        self.attributes(&mut attrs)?;
        let start = self.loc();
        let tag = if matches!(self.peek(), Some(Tok::Ident(_))) && !self.is_word("class") {
            self.tag()
        } else {
            self.eat_word("class");
            if matches!(self.peek(), Some(Tok::Ident(_))) { self.tag() } else { None }
        };
        if self.eat_punct("@") {
            let loc = self.loc();
            if !self.eat_word("flags") {
                return Err((loc, "expected `flags` after `@` (`enum Mask @flags { ... }`)".to_string()));
            }
            attrs.flags = true;
        }
        let mut underlying = None;
        if self.eat_punct(":") {
            let spec = self.specifiers(false)?;
            if !matches!(self.store.scalar(spec.ty), Some(super::Scalar::Int { .. } | super::Scalar::Bool)) {
                return Err((self.loc(), "an enum's underlying type is an integer type".to_string()));
            }
            underlying = Some(spec.ty);
        }
        self.attributes(&mut attrs)?;
        let id = match &tag {
            Some((name, loc)) => {
                if super::reserved_type_name(name) {
                    return Err((
                        *loc,
                        format!("`{name}` is a name the decompiled text uses itself: choose another"),
                    ));
                }
                self.store.enum_named(name)
            }
            None => {
                if !self.is_punct("{") {
                    return Err((
                        self.loc(),
                        format!("expected a name or `{{` after `enum`{}", self.found()),
                    ));
                }
                self.store.new_enum("")
            }
        };
        if attrs.flags {
            self.store.enum_mut(id).flags = true;
        }
        if let Some(u) = underlying {
            self.store.enum_mut(id).underlying = u;
        }
        if self.is_punct("{") {
            let open = self.loc();
            if let Some(defined) = self.store.enumeration(id).defined {
                return Err((
                    open,
                    format!(
                        "enum {} is already defined at line {}",
                        self.store.enumeration(id).name,
                        defined.line
                    ),
                ));
            }
            self.at += 1;
            self.store.enum_mut(id).defined = Some(tag.as_ref().map_or(start, |t| t.1));
            let mut next: i128 = 0;
            loop {
                if self.eat_punct("}") {
                    break;
                }
                let loc = self.loc();
                let Some(Tok::Ident(name)) = self.peek().cloned() else {
                    return Err((loc, format!("expected an enumerator name{}", self.found())));
                };
                self.at += 1;
                if self.eat_punct("=") {
                    next = self.expression()?;
                }
                if !(i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(&next) {
                    return Err((loc, format!("the value of `{name}` does not fit 64 bits")));
                }
                self.store.add_constant(name, id, next).map_err(|m| (loc, m))?;
                self.store.enum_mut(id).values.push((name.to_string(), next));
                next = next.checked_add(1).ok_or((loc, "enumerator value overflow".to_string()))?;
                if self.eat_punct(",") {
                    continue;
                }
                self.expect("}", "after the enumerators")?;
                break;
            }
            // A value beyond `int` takes a 64-bit underlying type (as gcc does) unless one was
            // given.
            if underlying.is_none() {
                let values = &self.store.enumeration(id).values;
                let wide =
                    values.iter().any(|&(_, v)| !(i128::from(i32::MIN)..=i128::from(u32::MAX)).contains(&v));
                let unsigned = values.iter().any(|&(_, v)| v > i128::from(i32::MAX));
                let name = match (wide, unsigned) {
                    (true, _) => "long long",
                    (false, true) => "unsigned int",
                    _ => "int",
                };
                if let Some(t) = self.store.named(name) {
                    self.store.enum_mut(id).underlying = t;
                }
            }
        }
        Ok(self.store.intern(Type::Enum(id)))
    }

    // ---- declarators ----

    /// A declarator; `abstract_ok`: the name may be missing (a type name, a parameter).
    fn declarator(&mut self, abstract_ok: bool) -> PResult<Declarator> {
        self.enter()?;
        // Pointers: each `*` records whether what it points to is const.
        let mut pointers = Vec::new();
        let mut pointee_const = None::<bool>;
        while self.is_punct("*") || self.is_punct("&") {
            self.at += 1;
            pointers.push(pointee_const.take().unwrap_or(false));
            let mut c = false;
            while let Some(Tok::Ident(w)) = self.peek() {
                if *w == "const" || *w == "__const" {
                    c = true;
                } else if !IGNORED_WORDS.contains(w) {
                    break;
                }
                self.at += 1;
            }
            pointee_const = Some(c);
        }
        // `(` opens a nested declarator unless it starts a parameter list.
        let nested = self.is_punct("(")
            && match self.peek_at(1) {
                Some(Tok::Punct("*" | "&" | "(" | "[")) => true,
                Some(Tok::Ident(w)) => {
                    !(BASE_WORDS.contains(w)
                        || matches!(*w, "struct" | "union" | "class" | "enum" | "const")
                        || self.store.named(w).is_some()
                        || IGNORED_WORDS.contains(w))
                }
                _ => false,
            };
        let (name, inner) = if nested {
            self.at += 1;
            let inner = self.declarator(abstract_ok)?;
            self.expect(")", "to close the declarator")?;
            (inner.name, inner.derives)
        } else {
            (self.declarator_name(), Vec::new())
        };
        if name.is_none() && !abstract_ok {
            self.leave();
            return Err((self.loc(), format!("expected a name{}", self.found())));
        }
        let mut suffixes = Vec::new();
        loop {
            if self.eat_punct("[") {
                if self.eat_punct("]") {
                    suffixes.push(Derive::Array(None));
                    continue;
                }
                let count = self.extent("an array length")?;
                self.expect("]", "after the array length")?;
                suffixes.push(Derive::Array(Some(count)));
            } else if self.is_punct("(") {
                self.at += 1;
                let (params, variadic) = self.parameters()?;
                suffixes.push(Derive::Function(params, variadic));
                // Trailing qualifiers of a method (`const`, `noexcept`, `override`).
                while self.eat_word("const") || self.eat_word("noexcept") || self.eat_word("override") {}
            } else {
                break;
            }
        }
        // Applied from the base outward: the pointers, then the suffixes from the last one
        // written (`int a[2][3]` is an array of 2 arrays of 3), then the nested declarator.
        let mut derives: Vec<Derive> = pointers.into_iter().map(Derive::Pointer).collect();
        derives.extend(suffixes.into_iter().rev());
        derives.extend(inner);
        self.leave();
        Ok(Declarator { name, derives })
    }

    /// An identifier, a C++-qualified name, `~Name` or `operator...` (function names in a
    /// `sig`).
    fn declarator_name(&mut self) -> Option<(String, Loc)> {
        let loc = self.loc();
        let mut name = String::new();
        loop {
            if self.is_punct("~") && matches!(self.peek_at(1), Some(Tok::Ident(_))) {
                name.push('~');
                self.at += 1;
            }
            match self.peek().cloned() {
                Some(Tok::Ident("operator")) => {
                    name.push_str("operator");
                    self.at += 1;
                    // The operator's symbol, up to its parameter list.
                    while let Some(&Tok::Punct(p)) = self.peek() {
                        if p == "(" && !name.ends_with("operator") {
                            break;
                        }
                        name.push_str(p);
                        self.at += 1;
                        if p == "(" {
                            if self.eat_punct(")") {
                                name.push(')');
                            }
                            break;
                        }
                    }
                }
                Some(Tok::Ident(w)) if !self.store.is_builtin(w) || name.ends_with("::") => {
                    name.push_str(w);
                    self.at += 1;
                }
                _ => break,
            }
            if self.is_punct("::") && matches!(self.peek_at(1), Some(Tok::Ident(_)) | Some(Tok::Punct("~"))) {
                name.push_str("::");
                self.at += 1;
                continue;
            }
            break;
        }
        (!name.is_empty()).then_some((name, loc))
    }

    fn parameters(&mut self) -> PResult<(Params, bool)> {
        let mut params = Vec::new();
        if self.eat_punct(")") {
            return Ok((params, false));
        }
        if self.is_word("void") && matches!(self.peek_at(1), Some(Tok::Punct(")"))) {
            self.at += 2;
            return Ok((params, false));
        }
        loop {
            if self.eat_punct("...") {
                self.expect(")", "after `...`")?;
                return Ok((params, true));
            }
            let spec = self.specifiers(false)?;
            let decl = self.declarator(true)?;
            let mut ty = self.apply(spec.ty, spec.is_const, decl.derives);
            // Arrays and functions are passed as pointers.
            match self.store.get(ty).clone() {
                Type::Array { of, .. } => ty = self.store.intern(Type::Pointer { to: of, is_const: false }),
                Type::Function { .. } => ty = self.store.intern(Type::Pointer { to: ty, is_const: false }),
                _ => {}
            }
            if self.eat_punct("=") {
                return Err((self.loc(), "default arguments are not part of a prototype here".to_string()));
            }
            params.push((decl.name.map(|n| n.0), ty));
            if self.eat_punct(",") {
                continue;
            }
            self.expect(")", "after the parameters")?;
            return Ok((params, false));
        }
    }

    fn apply(&mut self, base: TypeId, base_const: bool, derives: Vec<Derive>) -> TypeId {
        let mut ty = base;
        let mut first = true;
        for d in derives {
            ty = match d {
                Derive::Pointer(c) => {
                    let is_const = if first { base_const } else { c };
                    self.store.intern(Type::Pointer { to: ty, is_const })
                }
                Derive::Array(count) => self.store.intern(Type::Array { of: ty, count }),
                Derive::Function(params, variadic) => {
                    let params = params.into_iter().map(|p| p.1).collect();
                    self.store.intern(Type::Function { ret: ty, params, variadic })
                }
            };
            first = false;
        }
        ty
    }

    // ---- constant expressions ----

    /// A constant that is a size, an offset or a length: 0 to 2^32 - 1.
    fn extent(&mut self, what: &str) -> PResult<u64> {
        let loc = self.loc();
        let value = self.expression()?;
        if !(0..=MAX_EXTENT as i128).contains(&value) {
            return Err((loc, format!("{what} must be between 0 and 0xffffffff, not {value}")));
        }
        Ok(value as u64)
    }

    fn expression(&mut self) -> PResult<i128> {
        self.binary(0)
    }

    fn binary(&mut self, min: u8) -> PResult<i128> {
        self.enter()?;
        let mut left = self.unary()?;
        loop {
            let (op, prec) = match self.peek() {
                Some(Tok::Punct(p @ ("*" | "/" | "%"))) => (*p, 5),
                Some(Tok::Punct(p @ ("+" | "-"))) => (*p, 4),
                Some(Tok::Punct(p @ ("<<" | ">>"))) => (*p, 3),
                Some(Tok::Punct("&")) => ("&", 2),
                Some(Tok::Punct("^")) => ("^", 1),
                Some(Tok::Punct("|")) => ("|", 0),
                _ => break,
            };
            if prec < min {
                break;
            }
            let loc = self.loc();
            self.at += 1;
            let right = self.binary(prec + 1)?;
            let overflow = || (loc, "the constant expression overflows".to_string());
            left = match op {
                "*" => left.checked_mul(right).ok_or_else(overflow)?,
                "/" => left.checked_div(right).ok_or((loc, "division by zero".to_string()))?,
                "%" => left.checked_rem(right).ok_or((loc, "division by zero".to_string()))?,
                "+" => left.checked_add(right).ok_or_else(overflow)?,
                "-" => left.checked_sub(right).ok_or_else(overflow)?,
                "<<" => {
                    if !(0..64).contains(&right) {
                        return Err(overflow());
                    }
                    left.checked_mul(1i128 << right).ok_or_else(overflow)?
                }
                ">>" => {
                    if !(0..128).contains(&right) {
                        return Err(overflow());
                    }
                    left >> right
                }
                "&" => left & right,
                "^" => left ^ right,
                _ => left | right,
            };
            if !(-(1i128 << 64)..(1i128 << 64)).contains(&left) {
                return Err(overflow());
            }
        }
        self.leave();
        Ok(left)
    }

    fn unary(&mut self) -> PResult<i128> {
        let loc = self.loc();
        match self.peek().cloned() {
            Some(Tok::Int(v)) => {
                self.at += 1;
                if v > u128::from(u64::MAX) {
                    return Err((loc, "the constant does not fit 64 bits".to_string()));
                }
                Ok(v as i128)
            }
            Some(Tok::Punct("-")) => {
                self.at += 1;
                Ok(-self.unary()?)
            }
            Some(Tok::Punct("+")) => {
                self.at += 1;
                self.unary()
            }
            Some(Tok::Punct("~")) => {
                self.at += 1;
                Ok(!self.unary()?)
            }
            Some(Tok::Punct("(")) => {
                self.enter()?;
                self.at += 1;
                let v = self.expression()?;
                self.expect(")", "in the constant expression")?;
                self.leave();
                Ok(v)
            }
            Some(Tok::Ident("sizeof")) => {
                self.at += 1;
                self.expect("(", "after sizeof")?;
                let ty = self.type_name()?;
                self.expect(")", "after the type")?;
                super::layout::size_now(self.store, ty)
                    .map(i128::from)
                    .ok_or((loc, format!("sizeof: the size of `{}` is not known here", self.store.spell(ty))))
            }
            Some(Tok::Ident(w)) => match self.store.constant(w) {
                Some((_, v)) => {
                    self.at += 1;
                    Ok(v)
                }
                None => {
                    Err((loc, format!("`{w}` is not a constant (an enumerator defined above, or a number)")))
                }
            },
            _ => Err((loc, format!("expected a constant{}", self.found()))),
        }
    }

    /// A type name: specifiers and an abstract declarator (`struct Player *`, `int32_t[4]`).
    pub(crate) fn type_name(&mut self) -> PResult<TypeId> {
        let spec = self.specifiers(false)?;
        let decl = self.declarator(true)?;
        if let Some((name, loc)) = decl.name {
            return Err((loc, format!("a type is expected here, not a declaration of `{name}`")));
        }
        Ok(self.apply(spec.ty, spec.is_const, decl.derives))
    }
}

/// Reads `text` (a `types.h`) into `store`; returns what it found to report. The layouts are
/// computed afterwards ([`super::layout::finish`]).
pub fn parse_header(text: &str, store: &mut TypeStore) -> Vec<CProblem> {
    let tokens = match lex(text) {
        Ok(tokens) => tokens,
        Err((loc, message)) => {
            // Everything before the unreadable character still applies.
            let cut = text
                .lines()
                .take(loc.line.saturating_sub(1) as usize)
                .map(|l| l.len() + 1)
                .sum::<usize>()
                .min(text.len());
            let mut problems = vec![CProblem { level: Level::Error, loc, message }];
            if cut > 0
                && let Ok(tokens) = lex(&text[..cut])
            {
                let mut p = Parser::new(&tokens, store);
                p.file();
                problems.extend(p.problems);
            }
            return problems;
        }
    };
    let mut parser = Parser::new(&tokens, store);
    parser.file();
    parser.problems
}

/// A type name in a record (`"type": "struct Player *"`), read against `store`.
pub fn parse_type(text: &str, store: &mut TypeStore) -> PResult<TypeId> {
    let tokens = lex(text)?;
    let mut parser = Parser::new(&tokens, store);
    let ty = parser.type_name()?;
    if parser.peek().is_some() {
        return Err((parser.loc(), format!("unexpected text after the type{}", parser.found())));
    }
    Ok(ty)
}

/// A function prototype (`int32_t take_damage(struct Player *this, int32_t amount)`), read
/// against `store`.
pub fn parse_signature(text: &str, store: &mut TypeStore) -> PResult<Signature> {
    let tokens = lex(text)?;
    let mut parser = Parser::new(&tokens, store);
    let spec = parser.specifiers(false)?;
    let start = parser.loc();
    let decl = parser.declarator(false)?;
    parser.eat_punct(";");
    if parser.peek().is_some() {
        return Err((parser.loc(), format!("unexpected text after the prototype{}", parser.found())));
    }
    let Some((name, _)) = decl.name else {
        return Err((start, "the prototype needs the function's name".to_string()));
    };
    // The outermost derivation must be the function's parameter list.
    let mut derives = decl.derives;
    let Some(Derive::Function(params, variadic)) = derives.pop() else {
        return Err((start, "this is not a function prototype (a parameter list is missing)".to_string()));
    };
    let ret = parser.apply(spec.ty, spec.is_const, derives);
    if matches!(parser.store.get(parser.store.strip(ret)), Type::Array { .. } | Type::Function { .. }) {
        return Err((start, "a function cannot return an array or a function".to_string()));
    }
    Ok(Signature { name, ret, params, variadic })
}

/// The record a field record (`{"field": {"struct": "Player", ...}}`) names, created when
/// `types.h` does not declare it.
pub fn record_for_field(store: &mut TypeStore, name: &str, line: u32) -> Result<RecordId, String> {
    if super::reserved_type_name(name) {
        return Err(format!("`{name}` is a name the decompiled text uses itself"));
    }
    if name.is_empty() || !name.split("::").all(is_c_identifier) {
        return Err(format!("`{name}` is not a structure name (an identifier, or `A::B`)"));
    }
    let id = store.record_named(name, false, Loc { line, column: 0 });
    let record = store.record_mut(id);
    if record.defined.is_none() && record.members.is_empty() {
        record.from_fields = true;
    }
    Ok(id)
}

/// A C identifier: a letter or `_`, then letters, digits and `_`.
pub fn is_c_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::super::{Abi, Scalar};
    use super::*;

    fn store_of(text: &str) -> (TypeStore, Vec<CProblem>) {
        let mut store = TypeStore::new(Abi::SysV);
        let problems = parse_header(text, &mut store);
        (store, problems)
    }

    #[test]
    fn declarations() {
        let (s, problems) = store_of(
            "typedef struct Player Player;\n\
             enum Color { RED, GREEN = 5, BLUE };\n\
             enum Mask @flags : uint8_t { A = 1, B = 1 << 1 };\n\
             struct Player @size(0x40) {\n  int32_t id;\n  char name[16];\n  float pos[3] @ 0x20;\n  Player *next;\n  enum Color color;\n  void (*on_hit)(Player *self, int32_t damage);\n  union { int32_t i; float f; };\n};\n\
             typedef unsigned long long u64;\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        let p = s.record(s.record_by_name("Player").unwrap());
        assert_eq!(p.declared_size, Some(0x40));
        let names: Vec<_> = p.members.iter().map(|m| m.name.clone().unwrap_or_default()).collect();
        assert_eq!(names, ["id", "name", "pos", "next", "color", "on_hit", ""]);
        assert_eq!(p.members[2].explicit, Some(0x20));
        assert_eq!(s.declare(p.members[5].ty, "on_hit"), "void (*on_hit)(Player *, int32_t)");
        let color = s.enumeration(s.enum_by_name("Color").unwrap());
        assert_eq!(color.values, vec![("RED".into(), 0), ("GREEN".into(), 5), ("BLUE".into(), 6)]);
        let mask = s.enumeration(s.enum_by_name("Mask").unwrap());
        assert!(mask.flags);
        assert_eq!(mask.values[1].1, 2);
        assert_eq!(s.scalar(s.named("u64").unwrap()), Some(Scalar::Int { bits: 64, signed: false }));
    }

    #[test]
    fn signatures() {
        let (mut s, _) = store_of("struct Player { int32_t hp; };");
        let sig = parse_signature(
            "int32_t Player::take_damage(struct Player *this, int amount, const char *source, ...)",
            &mut s,
        )
        .unwrap();
        assert_eq!(sig.name, "Player::take_damage");
        assert_eq!(sig.params.len(), 3);
        assert_eq!(s.spell(sig.params[2].1), "const char *");
        assert!(sig.variadic);
        let sig = parse_signature("void f(void)", &mut s).unwrap();
        assert!(sig.params.is_empty());
        let sig = parse_signature("char *(*get(int))(int)", &mut s).unwrap();
        assert_eq!(s.spell(sig.ret), "char *(*)(int)");
        let sig = parse_signature("void g(int a[4], void cb(int))", &mut s).unwrap();
        assert_eq!(s.spell(sig.params[0].1), "int *");
        assert_eq!(s.spell(sig.params[1].1), "void (*)(int)");
        assert!(parse_signature("int x", &mut s).is_err());
        assert!(
            parse_signature("int f(Unknown *u)", &mut s).unwrap_err().1.contains("unknown type `Unknown`")
        );
        assert!(parse_signature("int f(int a) garbage", &mut s).is_err());
    }

    #[test]
    fn types() {
        let (mut s, _) = store_of("struct Node;");
        let t = parse_type("struct Node **", &mut s).unwrap();
        assert_eq!(s.spell(t), "struct Node **");
        let t = parse_type("unsigned", &mut s).unwrap();
        assert_eq!(s.spell(t), "unsigned int");
        let t = parse_type("long unsigned int", &mut s).unwrap();
        assert_eq!(s.spell(t), "unsigned long");
        let t = parse_type("const char * const", &mut s).unwrap();
        assert_eq!(s.spell(t), "const char *");
        assert!(parse_type("int x", &mut s).is_err());
        assert!(parse_type("long long long", &mut s).is_err());
        assert!(parse_type("unsigned float", &mut s).is_err());
    }

    #[test]
    fn errors_are_located_and_recovered() {
        let (s, problems) = store_of(
            "struct A { int x : 3; };\nstruct B { Unknown u; };\nstruct C { int y; };\nstruct D : C { };\n#include <x.h>\nstruct s_10_0 { int z; };\n",
        );
        let lines: Vec<(u32, Level)> = problems.iter().map(|p| (p.loc.line, p.level)).collect();
        assert_eq!(
            lines,
            [(1, Level::Error), (2, Level::Error), (4, Level::Error), (5, Level::Warning), (6, Level::Error)],
            "{problems:?}"
        );
        assert!(problems[0].message.contains("bit-fields"));
        assert!(s.record(s.record_by_name("C").unwrap()).defined.is_some());
    }

    #[test]
    fn constant_expressions() {
        let (s, problems) = store_of(
            "enum E { A = 1 << 4, B = (A | 3) * 2, C = sizeof(int64_t) + ~0, D = 0xffffffffffffffff };\nenum F { X = 1 << 200 };\nenum G { Y = 1 / 0 };\n",
        );
        let e = s.enumeration(s.enum_by_name("E").unwrap());
        assert_eq!(e.values.iter().map(|v| v.1).collect::<Vec<_>>(), [16, 38, 7, 0xffff_ffff_ffff_ffff]);
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn nesting_is_bounded() {
        let deep = format!("typedef int {}x{};", "(*".repeat(5000), ")".repeat(5000));
        let (_, problems) = store_of(&deep);
        assert!(problems[0].message.contains("nested"));
        let deep = format!("enum E {{ A = {}1{} }};", "(".repeat(5000), ")".repeat(5000));
        let (_, problems) = store_of(&deep);
        assert!(problems[0].message.contains("nested"));
    }
}
