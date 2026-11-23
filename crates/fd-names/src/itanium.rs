//! Itanium C++ ABI demangling (gcc, clang, mingw): <https://itanium-cxx-abi.github.io/cxx-abi/abi.html#mangling>.
//!
//! The parser builds a small tree in reused arrays (no allocation per name once the arrays have
//! grown); the printer writes the three forms of a name from it (`docs/internals/NAMES.md`): the full form as
//! `c++filt` prints it, the short qualified name and the C identifier. Every recursion, every
//! array and every output is bounded, so a hostile name costs at most [`MAX_INPUT`] bytes of
//! parsing and a fixed printing budget, whatever it contains.

use crate::ident::Ident;
use crate::{Kind, Out};

/// Longest mangled name parsed, in bytes; longer ones are left raw.
pub const MAX_INPUT: usize = 16 * 1024;
/// Deepest recursion of the parser and of the printer.
const MAX_DEPTH: u32 = 160;
/// Most nodes one name may create.
const MAX_NODES: usize = 1 << 15;
/// Most node visits one printing may make (substitutions make the tree a DAG: printing can be
/// exponential in its size).
const MAX_VISITS: u32 = 1 << 17;

type Id = u32;
const NONE: Id = u32::MAX;

/// A run of node ids in [`Itanium::lists`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct List {
    start: u32,
    len: u32,
}

/// A byte range of the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    start: u32,
    len: u32,
}

/// The standard abbreviations `Sa Sb Ss Si So Sd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StdSub {
    Allocator,
    BasicString,
    String,
    Istream,
    Ostream,
    Iostream,
}

impl StdSub {
    /// What `c++filt` prints (its default is the verbose expansion).
    fn text(self) -> &'static str {
        match self {
            StdSub::Allocator => "std::allocator",
            StdSub::BasicString => "std::basic_string",
            StdSub::String => "std::basic_string<char, std::char_traits<char>, std::allocator<char> >",
            StdSub::Istream => "std::basic_istream<char, std::char_traits<char> >",
            StdSub::Ostream => "std::basic_ostream<char, std::char_traits<char> >",
            StdSub::Iostream => "std::basic_iostream<char, std::char_traits<char> >",
        }
    }

    /// The short form (`std::string`).
    fn short(self) -> &'static str {
        match self {
            StdSub::Allocator => "std::allocator",
            StdSub::BasicString => "std::basic_string",
            StdSub::String => "std::string",
            StdSub::Istream => "std::istream",
            StdSub::Ostream => "std::ostream",
            StdSub::Iostream => "std::iostream",
        }
    }

    /// The unqualified class name, for constructors and destructors.
    fn base(self) -> &'static str {
        match self {
            StdSub::Allocator => "allocator",
            StdSub::BasicString | StdSub::String => "basic_string",
            StdSub::Istream => "basic_istream",
            StdSub::Ostream => "basic_ostream",
            StdSub::Iostream => "basic_iostream",
        }
    }
}

/// `<special-name>`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Special {
    Vtable,
    Vtt,
    Typeinfo,
    TypeinfoName,
    NonVirtualThunk,
    VirtualThunk,
    CovariantThunk,
    Guard,
    /// `GR`, with its sequence number.
    RefTemp(u32),
    /// `a`-in-`b`.
    ConstructionVtable,
    TlsInit,
    TlsWrapper,
    TransactionClone,
    NonTransactionClone,
    HiddenAlias,
    TemplateParamObject,
}

impl Special {
    fn prefix(self) -> &'static str {
        match self {
            Special::Vtable => "vtable for ",
            Special::Vtt => "VTT for ",
            Special::Typeinfo => "typeinfo for ",
            Special::TypeinfoName => "typeinfo name for ",
            Special::NonVirtualThunk => "non-virtual thunk to ",
            Special::VirtualThunk => "virtual thunk to ",
            Special::CovariantThunk => "covariant return thunk to ",
            Special::Guard => "guard variable for ",
            Special::RefTemp(_) => "reference temporary #",
            Special::ConstructionVtable => "construction vtable for ",
            Special::TlsInit => "TLS init function for ",
            Special::TlsWrapper => "TLS wrapper function for ",
            Special::TransactionClone => "transaction clone for ",
            Special::NonTransactionClone => "non-transaction clone for ",
            Special::HiddenAlias => "hidden alias for ",
            Special::TemplateParamObject => "template parameter object for ",
        }
    }

    /// The identifier suffix (`Rect__vtable`).
    fn ident(self) -> &'static str {
        match self {
            Special::Vtable => "vtable",
            Special::Vtt => "VTT",
            Special::Typeinfo => "typeinfo",
            Special::TypeinfoName => "typeinfo_name",
            Special::NonVirtualThunk => "thunk",
            Special::VirtualThunk => "vthunk",
            Special::CovariantThunk => "covariant_thunk",
            Special::Guard => "guard",
            Special::RefTemp(_) => "reftemp",
            Special::ConstructionVtable => "construction_vtable",
            Special::TlsInit => "tls_init",
            Special::TlsWrapper => "tls_wrapper",
            Special::TransactionClone => "tm_clone",
            Special::NonTransactionClone => "non_tm_clone",
            Special::HiddenAlias => "alias",
            Special::TemplateParamObject => "tparam_object",
        }
    }

    fn kind(self) -> Kind {
        match self {
            Special::Vtable => Kind::VTABLE,
            Special::Vtt | Special::ConstructionVtable => Kind::VTT,
            Special::Typeinfo => Kind::TYPEINFO,
            Special::TypeinfoName => Kind::TYPEINFO_NAME,
            Special::NonVirtualThunk | Special::VirtualThunk | Special::CovariantThunk => Kind::THUNK,
            Special::Guard => Kind::GUARD,
            Special::TlsInit | Special::TlsWrapper => Kind::TLS,
            _ => Kind::empty(),
        }
    }

    /// The thing named is a function (its parameters are part of it).
    fn of_encoding(self) -> bool {
        matches!(
            self,
            Special::NonVirtualThunk
                | Special::VirtualThunk
                | Special::CovariantThunk
                | Special::TransactionClone
                | Special::NonTransactionClone
                | Special::HiddenAlias
        )
    }
}

/// How an operator prints in an expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arity {
    Binary,
    Prefix,
    /// `++`, `--`: prefix with `_` after the code, else postfix.
    Increment,
    Call,
    Index,
    Cond,
    Member,
    NamedCast,
    OfType,
    OfExpr,
    New,
    Delete,
    /// Only an operator name (`operator co_await`, `::`).
    NameOnly,
}

struct Op {
    code: [u8; 2],
    text: &'static str,
    ident: &'static str,
    arity: Arity,
}

const fn op(code: &[u8; 2], text: &'static str, ident: &'static str, arity: Arity) -> Op {
    Op { code: *code, text, ident, arity }
}

/// The operators of `<operator-name>` and of expressions, by code.
const OPS: &[Op] = &[
    op(b"aa", "&&", "land", Arity::Binary),
    op(b"ad", "&", "addr", Arity::Prefix),
    op(b"an", "&", "and", Arity::Binary),
    op(b"aN", "&=", "and_assign", Arity::Binary),
    op(b"aS", "=", "assign", Arity::Binary),
    op(b"at", "alignof ", "alignof", Arity::OfType),
    op(b"aw", "co_await", "co_await", Arity::Prefix),
    op(b"az", "alignof ", "alignof", Arity::OfExpr),
    op(b"cc", "const_cast", "const_cast", Arity::NamedCast),
    op(b"cl", "()", "call", Arity::Call),
    op(b"cm", ",", "comma", Arity::Binary),
    op(b"co", "~", "compl", Arity::Prefix),
    op(b"da", "delete[]", "delete_array", Arity::Delete),
    op(b"dc", "dynamic_cast", "dynamic_cast", Arity::NamedCast),
    op(b"de", "*", "deref", Arity::Prefix),
    op(b"dl", "delete", "delete", Arity::Delete),
    op(b"ds", ".*", "dot_star", Arity::Binary),
    op(b"dt", ".", "dot", Arity::Member),
    op(b"dv", "/", "div", Arity::Binary),
    op(b"dV", "/=", "div_assign", Arity::Binary),
    op(b"eo", "^", "xor", Arity::Binary),
    op(b"eO", "^=", "xor_assign", Arity::Binary),
    op(b"eq", "==", "eq", Arity::Binary),
    op(b"ge", ">=", "ge", Arity::Binary),
    op(b"gs", "::", "global", Arity::NameOnly),
    op(b"gt", ">", "gt", Arity::Binary),
    op(b"ix", "[]", "index", Arity::Index),
    op(b"le", "<=", "le", Arity::Binary),
    op(b"ls", "<<", "shl", Arity::Binary),
    op(b"lS", "<<=", "shl_assign", Arity::Binary),
    op(b"lt", "<", "lt", Arity::Binary),
    op(b"mi", "-", "sub", Arity::Binary),
    op(b"mI", "-=", "sub_assign", Arity::Binary),
    op(b"ml", "*", "mul", Arity::Binary),
    op(b"mL", "*=", "mul_assign", Arity::Binary),
    op(b"mm", "--", "dec", Arity::Increment),
    op(b"na", "new[]", "new_array", Arity::New),
    op(b"ne", "!=", "ne", Arity::Binary),
    op(b"ng", "-", "neg", Arity::Prefix),
    op(b"nt", "!", "not", Arity::Prefix),
    op(b"nw", "new", "new", Arity::New),
    op(b"oo", "||", "lor", Arity::Binary),
    op(b"or", "|", "or", Arity::Binary),
    op(b"oR", "|=", "or_assign", Arity::Binary),
    op(b"pl", "+", "add", Arity::Binary),
    op(b"pL", "+=", "add_assign", Arity::Binary),
    op(b"pm", "->*", "arrow_star", Arity::Binary),
    op(b"pp", "++", "inc", Arity::Increment),
    op(b"ps", "+", "pos", Arity::Prefix),
    op(b"pt", "->", "arrow", Arity::Member),
    op(b"qu", "?", "cond", Arity::Cond),
    op(b"rc", "reinterpret_cast", "reinterpret_cast", Arity::NamedCast),
    op(b"rm", "%", "mod", Arity::Binary),
    op(b"rM", "%=", "mod_assign", Arity::Binary),
    op(b"rs", ">>", "shr", Arity::Binary),
    op(b"rS", ">>=", "shr_assign", Arity::Binary),
    op(b"sc", "static_cast", "static_cast", Arity::NamedCast),
    op(b"ss", "<=>", "cmp", Arity::Binary),
    op(b"st", "sizeof ", "sizeof", Arity::OfType),
    op(b"sz", "sizeof ", "sizeof", Arity::OfExpr),
    op(b"te", "typeid ", "typeid", Arity::OfExpr),
    op(b"ti", "typeid ", "typeid", Arity::OfType),
];

fn find_op(a: u8, b: u8) -> Option<u8> {
    OPS.iter().position(|o| o.code == [a, b]).map(|i| i as u8)
}

fn op_at(index: u8) -> &'static Op {
    OPS.get(index as usize).unwrap_or(&OPS[0])
}

const CV_CONST: u8 = 1;
const CV_VOLATILE: u8 = 2;
const CV_RESTRICT: u8 = 4;
const REF_NONE: u8 = 0;
const REF_L: u8 = 1;
const REF_R: u8 = 2;

#[derive(Clone, Copy, Debug)]
enum Node {
    /// An identifier of the input.
    Source(Span),
    Text(&'static str),
    Std(StdSub),
    /// `prefix::name`.
    Nested {
        prefix: Id,
        name: Id,
    },
    /// `name<args>`.
    Template {
        name: Id,
        args: List,
    },
    AbiTag {
        name: Id,
        tag: Span,
    },
    /// `variant` is the digit of `C1`..`C5` / `D0`..`D5`.
    Ctor {
        class: Id,
        variant: u8,
    },
    Dtor {
        class: Id,
        variant: u8,
    },
    Operator(u8),
    Conversion(Id),
    LiteralOperator(Span),
    VendorOperator(Span),
    Lambda {
        params: List,
        number: u32,
    },
    Unnamed(u32),
    Binding(List),
    /// `encoding::entity`.
    Local {
        encoding: Id,
        entity: Id,
    },
    DefaultArg {
        number: u32,
        entity: Id,
    },
    StringLiteral,
    Function {
        name: Id,
        ret: Id,
        params: List,
        cv: u8,
        ref_q: u8,
    },
    Special {
        what: Special,
        a: Id,
        b: Id,
    },
    CloneSuffix {
        inner: Id,
        suffix: Span,
    },
    Qualified {
        inner: Id,
        cv: u8,
    },
    Vendor {
        inner: Id,
        name: Span,
    },
    Pointer(Id),
    LRef(Id),
    RRef(Id),
    /// `inner` followed by fixed text (`_Complex`, `_Imaginary`).
    Postfixed {
        inner: Id,
        text: &'static str,
    },
    FunctionType {
        ret: Id,
        params: List,
        cv: u8,
        ref_q: u8,
        noexcept: bool,
    },
    /// `dim` is `NONE`, a number (`Source`) or an expression.
    Array {
        elem: Id,
        dim: Id,
    },
    PtrMem {
        class: Id,
        member: Id,
    },
    Vector {
        elem: Id,
        dim: Id,
    },
    Elaborated {
        keyword: &'static str,
        name: Id,
    },
    PackExpansion(Id),
    Pack(List),
    /// `T_`: what it stands for is decided when printing, as `c++filt` does (a substitution of
    /// a template parameter is that parameter in the scope it is used in): the arguments of
    /// the innermost function template being printed, else `parsed`, the argument the parser
    /// saw (or a `Forward`, or `NONE`).
    TParam {
        index: u32,
        parsed: Id,
    },
    /// A template parameter referenced before its argument is known (`cv T_`), resolved after.
    Forward {
        index: u32,
        target: Id,
    },
    Decltype(Id),
    // Expressions.
    Literal {
        ty: Id,
        value: Span,
        negative: bool,
    },
    Bool(bool),
    Unary {
        op: u8,
        e: Id,
    },
    Postfix {
        op: u8,
        e: Id,
    },
    Binary {
        op: u8,
        l: Id,
        r: Id,
    },
    Cond {
        c: Id,
        t: Id,
        f: Id,
    },
    Call {
        f: Id,
        args: List,
    },
    /// `(ty)(e)` / `ty(args)`.
    Cast {
        ty: Id,
        args: List,
    },
    NamedCast {
        op: u8,
        ty: Id,
        e: Id,
    },
    /// `sizeof (x)` and the like: the operator's text and its operand.
    OfOperand {
        op: u8,
        e: Id,
    },
    Member {
        e: Id,
        arrow: bool,
        name: Id,
    },
    Index {
        a: Id,
        b: Id,
    },
    Param(u32),
    SizeofPack(Id),
    ExpandExpr(Id),
    InitList {
        ty: Id,
        args: List,
    },
    Throw(Id),
    Noexcept(Id),
    Global(Id),
    Fold {
        op: u8,
        left: bool,
        a: Id,
        b: Id,
    },
}

/// What the name is, gathered while parsing.
#[derive(Clone, Copy, Debug, Default)]
struct NameState {
    ends_with_template_args: bool,
    ctor_dtor_conversion: bool,
    cv: u8,
    ref_q: u8,
}

/// Parses and prints Itanium names; owns every buffer, reused across names.
#[derive(Default)]
pub struct Itanium {
    input: Vec<u8>,
    pos: usize,
    depth: u32,
    nodes: Vec<Node>,
    lists: Vec<Id>,
    /// Elements of lists being parsed (lists nest).
    stack: Vec<Id>,
    subs: Vec<Id>,
    /// The template arguments `T_` refers to.
    params: Vec<Id>,
    /// Saved `params` of enclosing encodings.
    saved: Vec<Id>,
    /// Unresolved `Forward` nodes.
    forward: Vec<Id>,
    permit_forward: bool,
}

impl Itanium {
    /// Demangles `raw` (a `_Z` name without any `@VERSION` suffix) into `out`; `false` when it
    /// is not a valid Itanium name (then `out` is left empty).
    pub fn demangle(&mut self, raw: &str, out: &mut Out) -> bool {
        out.clear();
        if raw.len() > MAX_INPUT {
            return false;
        }
        let Some(root) = self.parse(raw.as_bytes()) else { return false };
        let kind = self.kind(root);
        let function = self.function_of(root);
        out.spans.clear();
        let mut p = Printer::new(self, &mut out.full, Mode::Full);
        p.capture = function;
        p.spans = Some(&mut out.spans);
        let full_ok = p.print(root).is_ok();
        let full_truncated = p.truncated;
        let captured = p.captured;
        let captured_name = p.captured_name;
        if !full_ok && !full_truncated {
            out.clear();
            return false;
        }
        if full_truncated {
            out.full.push('\u{2026}');
        }
        // The short form is the name as the full form printed it when nothing in the name
        // prints differently in it (templates, ABI tags, lambdas, abbreviations, local names).
        let name = if function == NONE { root } else { self.function_name(function) };
        let reused = match (function == NONE, captured_name) {
            (true, _) if !full_truncated && self.same_in_short(name, 0) => Some((0, out.full.len())),
            (false, Some(span)) if root == function && self.same_in_short(name, 0) => Some(span),
            _ => None,
        };
        match reused.and_then(|(start, end)| out.full.get(start..end)) {
            Some(text) => {
                out.short.clear();
                out.short.push_str(text);
            }
            None => {
                let mut p = Printer::new(self, &mut out.short, Mode::Short);
                let _ = p.print_short(root);
            }
        }
        let mut spell = Ident::new(&mut out.ident);
        let printed = Printed { full: &out.full, spans: &out.spans };
        self.ident(root, &mut spell, &mut out.tmp, &printed, 0);
        // The parameter list as the full form printed it, and the function's qualifiers.
        if let (Some((start, end)), Node::Function { cv, ref_q, .. }) = (captured, self.node(function)) {
            out.params.push_str(out.full.get(start..end).unwrap_or(""));
            let mut p = Printer::new(self, &mut out.tmp, Mode::Full);
            if p.quals(cv).and_then(|_| p.ref_qual(ref_q)).is_ok() {
                out.params.push_str(&out.tmp);
            }
        }
        out.kind = kind | if full_truncated { Kind::TRUNCATED } else { Kind::empty() };
        true
    }

    /// Demangles a bare `<type>` (an RTTI type name such as `9Separator` or `N5Godot4NodeE`):
    /// its full form into `out.full`, its identifier into `out.ident`.
    pub fn demangle_type(&mut self, raw: &[u8], out: &mut Out) -> bool {
        out.clear();
        if raw.len() > MAX_INPUT {
            return false;
        }
        self.reset(raw);
        let Some(ty) = self.parse_type() else { return false };
        if self.pos != self.input.len() {
            return false;
        }
        let mut p = Printer::new(self, &mut out.full, Mode::Full);
        if p.print(ty).is_err() {
            out.clear();
            return false;
        }
        let mut p = Printer::new(self, &mut out.short, Mode::Short);
        let _ = p.print(ty);
        let mut spell = Ident::new(&mut out.ident);
        self.ident_type(ty, &mut spell, &mut out.tmp, &Printed::default(), 0);
        true
    }

    /// Where the parser stopped on a name it could not demangle (for reports), or why printing
    /// failed (`None` when it demangles).
    pub fn failure(&mut self, raw: &str) -> Option<String> {
        match self.parse(raw.as_bytes()) {
            None => Some(format!(
                "parse stopped at byte {} (`{}`)",
                self.pos,
                raw.get(self.pos..).unwrap_or("").chars().take(24).collect::<String>()
            )),
            Some(root) => {
                let mut text = String::new();
                let mut p = Printer::new(self, &mut text, Mode::Full);
                match p.print(root) {
                    Ok(()) => None,
                    Err(Stop) if p.truncated => None,
                    Err(Stop) => Some(format!("printing stopped after `{text}`")),
                }
            }
        }
    }

    fn reset(&mut self, raw: &[u8]) {
        self.input.clear();
        self.input.extend_from_slice(raw);
        self.pos = 0;
        self.depth = 0;
        self.nodes.clear();
        self.lists.clear();
        self.stack.clear();
        self.subs.clear();
        self.params.clear();
        self.saved.clear();
        self.forward.clear();
        self.permit_forward = false;
    }

    fn parse(&mut self, raw: &[u8]) -> Option<Id> {
        self.reset(raw);
        if !self.eat_str(b"_Z") {
            return None;
        }
        let mut root = self.parse_encoding()?;
        // Vendor clone suffixes (`.cold`, `.isra.0`, `.constprop.0.isra.0`).
        while self.peek() == Some(b'.') {
            let start = self.pos;
            self.pos += 1;
            if self.peek().is_some_and(|c| c.is_ascii_lowercase() || c == b'_') {
                while self.peek().is_some_and(|c| c.is_ascii_lowercase() || c == b'_') {
                    self.pos += 1;
                }
            } else if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            while self.peek() == Some(b'.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            // A suffix that starts with digits is one number.
            if self.input.get(start + 1).is_some_and(|c| c.is_ascii_digit()) {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            let suffix = Span { start: start as u32, len: (self.pos - start) as u32 };
            root = self.make(Node::CloneSuffix { inner: root, suffix })?;
        }
        (self.pos == self.input.len()).then_some(root)
    }

    // ---- input ----------------------------------------------------------------------------

    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.input.get(self.pos + offset).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_str(&mut self, s: &[u8]) -> bool {
        if self.input.get(self.pos..self.pos + s.len()) == Some(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: u8) -> Option<()> {
        self.eat(c).then_some(())
    }

    /// A decimal number (at most 9 digits).
    fn number(&mut self) -> Option<u32> {
        let start = self.pos;
        let mut value: u32 = 0;
        while let Some(c) = self.peek().filter(u8::is_ascii_digit) {
            if self.pos - start >= 9 {
                return None;
            }
            value = value * 10 + u32::from(c - b'0');
            self.pos += 1;
        }
        (self.pos > start).then_some(value)
    }

    /// The digits of a (possibly negative) number, as a span.
    fn number_span(&mut self) -> Option<(Span, bool)> {
        let negative = self.eat(b'n');
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        (self.pos > start).then_some((Span { start: start as u32, len: (self.pos - start) as u32 }, negative))
    }

    /// `<seq-id> _` in base 36, or `_` alone (0); the value is one more than the number written.
    fn seq_id(&mut self) -> Option<usize> {
        if self.eat(b'_') {
            return Some(0);
        }
        let mut value: usize = 0;
        let start = self.pos;
        while let Some(c) = self.peek() {
            let digit = match c {
                b'0'..=b'9' => c - b'0',
                b'A'..=b'Z' => c - b'A' + 10,
                _ => break,
            };
            if self.pos - start >= 6 {
                return None;
            }
            value = value * 36 + usize::from(digit);
            self.pos += 1;
        }
        (self.pos > start && self.eat(b'_')).then_some(value + 1)
    }

    /// `_ <digit>` / `__ <number> _` discriminators are skipped (not printed).
    fn discriminator(&mut self) {
        if self.peek() == Some(b'_') {
            if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 2;
            } else if self.peek_at(1) == Some(b'_') {
                let save = self.pos;
                self.pos += 2;
                if self.number().is_none() || !self.eat(b'_') {
                    self.pos = save;
                }
            }
        }
    }

    // ---- arena ----------------------------------------------------------------------------

    fn make(&mut self, node: Node) -> Option<Id> {
        if self.nodes.len() >= MAX_NODES {
            return None;
        }
        self.nodes.push(node);
        Some((self.nodes.len() - 1) as Id)
    }

    fn node(&self, id: Id) -> Node {
        self.nodes.get(id as usize).copied().unwrap_or(Node::Text(""))
    }

    /// The list of the stack elements from `mark` on (which are removed from the stack).
    fn finish_list(&mut self, mark: usize) -> List {
        let start = self.lists.len() as u32;
        let items = self.stack.get(mark..).unwrap_or(&[]);
        self.lists.extend_from_slice(items);
        self.stack.truncate(mark);
        List { start, len: self.lists.len() as u32 - start }
    }

    fn items(&self, list: List) -> &[Id] {
        self.lists.get(list.start as usize..(list.start + list.len) as usize).unwrap_or(&[])
    }

    fn enter(&mut self) -> Option<()> {
        self.depth += 1;
        (self.depth <= MAX_DEPTH).then_some(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    // ---- encodings and names --------------------------------------------------------------

    fn parse_encoding(&mut self) -> Option<Id> {
        self.enter()?;
        let result = self.parse_encoding_inner();
        self.leave();
        result
    }

    fn parse_encoding_inner(&mut self) -> Option<Id> {
        if matches!(self.peek(), Some(b'G' | b'T')) {
            return self.parse_special_name();
        }
        // The template parameters of an encoding are not those of the context it is nested in.
        let saved = self.saved.len();
        self.saved.extend_from_slice(&self.params);
        self.params.clear();
        let result = self.parse_encoding_body();
        self.params.clear();
        let outer = self.saved.get(saved..).unwrap_or(&[]);
        self.params.extend_from_slice(outer);
        self.saved.truncate(saved);
        result
    }

    fn parse_encoding_body(&mut self) -> Option<Id> {
        let mut state = NameState::default();
        let name = self.parse_name(Some(&mut state))?;
        if self.pos == self.input.len() || matches!(self.peek(), Some(b'E' | b'.')) {
            return Some(name);
        }
        let ret = if state.ends_with_template_args && !state.ctor_dtor_conversion {
            self.parse_type()?
        } else {
            NONE
        };
        let mark = self.stack.len();
        if !self.eat(b'v') {
            loop {
                let param = self.parse_type()?;
                self.stack.push(param);
                if self.pos == self.input.len() || matches!(self.peek(), Some(b'E' | b'.')) {
                    break;
                }
            }
        }
        let params = self.finish_list(mark);
        self.make(Node::Function { name, ret, params, cv: state.cv, ref_q: state.ref_q })
    }

    fn parse_special_name(&mut self) -> Option<Id> {
        let what = match (self.peek()?, self.peek_at(1)?) {
            (b'T', b'V') => Special::Vtable,
            (b'T', b'T') => Special::Vtt,
            (b'T', b'I') => Special::Typeinfo,
            (b'T', b'S') => Special::TypeinfoName,
            (b'T', b'h') => Special::NonVirtualThunk,
            (b'T', b'v') => Special::VirtualThunk,
            (b'T', b'c') => Special::CovariantThunk,
            (b'T', b'C') => Special::ConstructionVtable,
            (b'T', b'H') => Special::TlsInit,
            (b'T', b'W') => Special::TlsWrapper,
            (b'T', b'A') => Special::TemplateParamObject,
            (b'G', b'V') => Special::Guard,
            (b'G', b'R') => Special::RefTemp(0),
            (b'G', b'A') => Special::HiddenAlias,
            (b'G', b'T') => match self.peek_at(2)? {
                b't' => Special::TransactionClone,
                b'n' => Special::NonTransactionClone,
                _ => return None,
            },
            _ => return None,
        };
        // A thunk's call offsets start with the letter of its code (`Th`, `Tv`, `Tc`).
        self.pos += match what {
            Special::NonVirtualThunk | Special::VirtualThunk | Special::CovariantThunk => 1,
            Special::TransactionClone | Special::NonTransactionClone => 3,
            _ => 2,
        };
        let (what, a, b) = match what {
            Special::Vtable | Special::Vtt | Special::Typeinfo | Special::TypeinfoName => {
                (what, self.parse_type()?, NONE)
            }
            Special::NonVirtualThunk => {
                self.call_offset(b'h')?;
                (what, self.parse_encoding()?, NONE)
            }
            Special::VirtualThunk => {
                self.call_offset(b'v')?;
                (what, self.parse_encoding()?, NONE)
            }
            Special::CovariantThunk => {
                self.pos += 1;
                let first = self.peek()?;
                self.call_offset(first)?;
                let second = self.peek()?;
                self.call_offset(second)?;
                (what, self.parse_encoding()?, NONE)
            }
            Special::ConstructionVtable => {
                let derived = self.parse_type()?;
                self.number()?;
                self.expect(b'_')?;
                let base = self.parse_type()?;
                (what, base, derived)
            }
            Special::TlsInit | Special::TlsWrapper | Special::Guard => (what, self.parse_name(None)?, NONE),
            Special::RefTemp(_) => {
                let name = self.parse_name(None)?;
                let number = if self.eat(b'_') { 0 } else { self.seq_id()? as u32 };
                (Special::RefTemp(number), name, NONE)
            }
            Special::TransactionClone | Special::NonTransactionClone | Special::HiddenAlias => {
                (what, self.parse_encoding()?, NONE)
            }
            Special::TemplateParamObject => (what, self.parse_template_arg()?, NONE),
        };
        self.make(Node::Special { what, a, b })
    }

    /// `h <number> _` or `v <number> _ <number> _` after `first`.
    fn call_offset(&mut self, first: u8) -> Option<()> {
        match first {
            b'h' => {
                self.pos += 1;
                self.number_span()?;
                self.expect(b'_')
            }
            b'v' => {
                self.pos += 1;
                self.number_span()?;
                self.expect(b'_')?;
                self.number_span()?;
                self.expect(b'_')
            }
            _ => None,
        }
    }

    fn parse_name(&mut self, state: Option<&mut NameState>) -> Option<Id> {
        self.enter()?;
        let result = self.parse_name_inner(state);
        self.leave();
        result
    }

    fn parse_name_inner(&mut self, mut state: Option<&mut NameState>) -> Option<Id> {
        match self.peek()? {
            b'N' => return self.parse_nested_name(state),
            b'Z' => return self.parse_local_name(state),
            _ => {}
        }
        let tag = state.is_some();
        // <unscoped-template-name> as a substitution.
        if self.peek() == Some(b'S') && self.peek_at(1) != Some(b't') {
            let sub = self.parse_substitution()?;
            if self.peek() != Some(b'I') {
                return None;
            }
            let args = self.parse_template_args(tag)?;
            if let Some(state) = state.as_deref_mut() {
                state.ends_with_template_args = true;
            }
            return self.make(Node::Template { name: sub, args });
        }
        let name = self.parse_unscoped_name(state.as_deref_mut())?;
        if self.peek() == Some(b'I') {
            self.subs.push(name);
            let args = self.parse_template_args(tag)?;
            if let Some(state) = state {
                state.ends_with_template_args = true;
            }
            return self.make(Node::Template { name, args });
        }
        Some(name)
    }

    fn parse_unscoped_name(&mut self, state: Option<&mut NameState>) -> Option<Id> {
        let std = self.eat_str(b"St");
        self.eat(b'L');
        let name = self.parse_unqualified_name(state, NONE)?;
        if std {
            let prefix = self.make(Node::Text("std"))?;
            self.make(Node::Nested { prefix, name })
        } else {
            Some(name)
        }
    }

    /// `scope` is the name so far (for constructors and destructors).
    fn parse_unqualified_name(&mut self, state: Option<&mut NameState>, scope: Id) -> Option<Id> {
        let c = self.peek()?;
        let mut name = if c.is_ascii_digit() {
            self.parse_source_name()?
        } else if c == b'U' {
            self.parse_unnamed_type_name()?
        } else if c == b'D' && self.peek_at(1) == Some(b'C') {
            self.pos += 2;
            let mark = self.stack.len();
            while !self.eat(b'E') {
                let n = self.parse_source_name()?;
                self.stack.push(n);
            }
            let list = self.finish_list(mark);
            self.make(Node::Binding(list))?
        } else if c == b'C' || (c == b'D' && matches!(self.peek_at(1), Some(b'0'..=b'5'))) {
            self.parse_ctor_dtor(state, scope)?
        } else {
            self.parse_operator_name(state)?
        };
        while self.peek() == Some(b'B') {
            self.pos += 1;
            let tag = self.source_span()?;
            name = self.make(Node::AbiTag { name, tag })?;
        }
        Some(name)
    }

    fn source_span(&mut self) -> Option<Span> {
        let len = self.number()? as usize;
        let start = self.pos;
        if len == 0 || start + len > self.input.len() {
            return None;
        }
        self.pos += len;
        Some(Span { start: start as u32, len: len as u32 })
    }

    fn parse_source_name(&mut self) -> Option<Id> {
        let span = self.source_span()?;
        let text = self.input.get(span.start as usize..(span.start + span.len) as usize)?;
        // `_GLOBAL__N_1`, `_GLOBAL_.N.1`, `_GLOBAL_$N$1`: the anonymous namespace.
        if text.len() >= 10
            && text.starts_with(b"_GLOBAL_")
            && matches!(text[8], b'.' | b'_' | b'$')
            && text[9] == b'N'
        {
            return self.make(Node::Text("(anonymous namespace)"));
        }
        self.make(Node::Source(span))
    }

    fn parse_unnamed_type_name(&mut self) -> Option<Id> {
        if self.eat_str(b"Ut") {
            let number = if self.eat(b'_') { 1 } else { self.number()? + 2 };
            if number > 1 {
                self.expect(b'_')?;
            }
            return self.make(Node::Unnamed(number));
        }
        if self.eat_str(b"Ul") {
            // Explicit template parameters of a generic lambda are not supported.
            if matches!(self.peek(), Some(b'T')) && matches!(self.peek_at(1), Some(b'y' | b'n' | b't' | b'p'))
            {
                return None;
            }
            let mark = self.stack.len();
            if !self.eat(b'v') {
                while self.peek() != Some(b'E') {
                    let t = self.parse_type()?;
                    self.stack.push(t);
                }
            }
            self.expect(b'E')?;
            let params = self.finish_list(mark);
            let number = if self.eat(b'_') {
                1
            } else {
                let n = self.number()? + 2;
                self.expect(b'_')?;
                n
            };
            return self.make(Node::Lambda { params, number });
        }
        None
    }

    fn parse_ctor_dtor(&mut self, state: Option<&mut NameState>, scope: Id) -> Option<Id> {
        if scope == NONE {
            return None;
        }
        if let Some(state) = state {
            state.ctor_dtor_conversion = true;
        }
        if self.eat(b'C') {
            let inheriting = self.eat(b'I');
            let variant = self.peek()?;
            if !matches!(variant, b'1'..=b'5') {
                return None;
            }
            self.pos += 1;
            if inheriting {
                self.parse_name(None)?;
            }
            return self.make(Node::Ctor { class: scope, variant });
        }
        self.expect(b'D')?;
        let variant = self.peek()?;
        if !matches!(variant, b'0'..=b'5') {
            return None;
        }
        self.pos += 1;
        self.make(Node::Dtor { class: scope, variant })
    }

    fn parse_operator_name(&mut self, state: Option<&mut NameState>) -> Option<Id> {
        let a = self.peek()?;
        let b = self.peek_at(1)?;
        match (a, b) {
            (b'c', b'v') => {
                self.pos += 2;
                // `cv T_ I..E`: the conversion's type may name template parameters whose
                // arguments follow.
                let saved = self.permit_forward;
                self.permit_forward = true;
                let ty = self.parse_type();
                self.permit_forward = saved;
                if let Some(state) = state {
                    state.ctor_dtor_conversion = true;
                }
                self.make(Node::Conversion(ty?))
            }
            (b'l', b'i') => {
                self.pos += 2;
                let span = self.source_span()?;
                self.make(Node::LiteralOperator(span))
            }
            (b'v', b'0'..=b'9') => {
                self.pos += 2;
                let span = self.source_span()?;
                self.make(Node::VendorOperator(span))
            }
            _ => {
                let index = find_op(a, b)?;
                self.pos += 2;
                self.make(Node::Operator(index))
            }
        }
    }

    fn parse_nested_name(&mut self, mut state: Option<&mut NameState>) -> Option<Id> {
        self.expect(b'N')?;
        let cv = self.cv_qualifiers();
        let ref_q = if self.eat(b'O') {
            REF_R
        } else if self.eat(b'R') {
            REF_L
        } else {
            REF_NONE
        };
        if self.peek() == Some(b'H') {
            // C++23 explicit object parameter.
            return None;
        }
        if let Some(state) = state.as_deref_mut() {
            state.cv = cv;
            state.ref_q = ref_q;
        }
        let tag = state.is_some();
        let mut so_far = NONE;
        loop {
            if self.eat(b'E') {
                break;
            }
            if let Some(state) = state.as_deref_mut() {
                state.ends_with_template_args = false;
            }
            self.eat(b'L');
            let c = self.peek()?;
            if c == b'M' {
                // <data-member-prefix>: the name before is a member's.
                if so_far == NONE {
                    return None;
                }
                self.pos += 1;
                continue;
            }
            if c == b'T' {
                let param = self.parse_template_param()?;
                so_far = self.push_component(so_far, param)?;
                self.subs.push(so_far);
            } else if c == b'I' {
                if so_far == NONE {
                    return None;
                }
                let args = self.parse_template_args(tag)?;
                so_far = self.make(Node::Template { name: so_far, args })?;
                if let Some(state) = state.as_deref_mut() {
                    state.ends_with_template_args = true;
                }
                self.subs.push(so_far);
            } else if c == b'D' && matches!(self.peek_at(1), Some(b't' | b'T')) {
                let d = self.parse_decltype()?;
                so_far = self.push_component(so_far, d)?;
                self.subs.push(so_far);
            } else if c == b'S' && self.peek_at(1) == Some(b't') {
                self.pos += 2;
                let std = self.make(Node::Text("std"))?;
                so_far = self.push_component(so_far, std)?;
            } else if c == b'S' {
                let sub = self.parse_substitution()?;
                so_far = self.push_component(so_far, sub)?;
            } else {
                let name = self.parse_unqualified_name(state.as_deref_mut(), so_far)?;
                so_far = self.push_component(so_far, name)?;
                self.subs.push(so_far);
            }
        }
        if so_far == NONE {
            return None;
        }
        // The whole name is not a candidate (a type that uses it adds it again).
        if self.subs.last() == Some(&so_far) {
            self.subs.pop();
        }
        Some(so_far)
    }

    fn push_component(&mut self, so_far: Id, name: Id) -> Option<Id> {
        if so_far == NONE { Some(name) } else { self.make(Node::Nested { prefix: so_far, name }) }
    }

    fn parse_local_name(&mut self, state: Option<&mut NameState>) -> Option<Id> {
        self.expect(b'Z')?;
        self.enter()?;
        let encoding = if matches!(self.peek(), Some(b'G' | b'T')) {
            self.parse_special_name()
        } else {
            let saved = self.saved.len();
            self.saved.extend_from_slice(&self.params);
            self.params.clear();
            let encoding = self.parse_encoding_body();
            // The entity is inside the function: its template parameters are in scope. They
            // are dropped again by the encoding this local name belongs to.
            self.saved.truncate(saved);
            encoding
        };
        self.leave();
        let encoding = encoding?;
        self.expect(b'E')?;
        if self.eat(b's') {
            self.discriminator();
            let entity = self.make(Node::StringLiteral)?;
            return self.make(Node::Local { encoding, entity });
        }
        if self.eat(b'd') {
            let number = if self.eat(b'_') {
                1
            } else {
                let n = self.number()? + 2;
                self.expect(b'_')?;
                n
            };
            let name = self.parse_name(state)?;
            let entity = self.make(Node::DefaultArg { number, entity: name })?;
            return self.make(Node::Local { encoding, entity });
        }
        let entity = self.parse_name(state)?;
        self.discriminator();
        self.make(Node::Local { encoding, entity })
    }

    fn parse_substitution(&mut self) -> Option<Id> {
        self.expect(b'S')?;
        let std = match self.peek()? {
            b'a' => Some(StdSub::Allocator),
            b'b' => Some(StdSub::BasicString),
            b's' => Some(StdSub::String),
            b'i' => Some(StdSub::Istream),
            b'o' => Some(StdSub::Ostream),
            b'd' => Some(StdSub::Iostream),
            _ => None,
        };
        if let Some(std) = std {
            self.pos += 1;
            return self.make(Node::Std(std));
        }
        let index = self.seq_id()?;
        self.subs.get(index).copied()
    }

    fn parse_template_param(&mut self) -> Option<Id> {
        self.expect(b'T')?;
        let index = if self.eat(b'_') {
            0
        } else {
            let n = self.number()? as usize + 1;
            self.expect(b'_')?;
            n
        };
        let parsed = match self.params.get(index) {
            Some(&arg) => arg,
            None if self.permit_forward => {
                let id = self.make(Node::Forward { index: index as u32, target: NONE })?;
                self.forward.push(id);
                id
            }
            None => NONE,
        };
        self.make(Node::TParam { index: index as u32, parsed })
    }

    /// `I <template-arg>+ E`. With `tag` (the arguments of the name being demangled, not of a
    /// type inside it), they become what `T_` refers to.
    fn parse_template_args(&mut self, tag: bool) -> Option<List> {
        self.expect(b'I')?;
        self.enter()?;
        if tag {
            self.params.clear();
        }
        let mark = self.stack.len();
        let mut ok = true;
        while !self.eat(b'E') {
            match self.parse_template_arg() {
                Some(arg) => {
                    if tag {
                        self.params.push(arg);
                    }
                    self.stack.push(arg);
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        self.leave();
        let list = self.finish_list(mark);
        if !ok {
            return None;
        }
        if tag {
            self.resolve_forward();
        }
        Some(list)
    }

    /// Resolves the `Forward` nodes against the template arguments just parsed.
    fn resolve_forward(&mut self) {
        let mut i = 0;
        while i < self.forward.len() {
            let id = self.forward[i];
            if let Some(Node::Forward { index, .. }) = self.nodes.get(id as usize).copied()
                && let Some(&target) = self.params.get(index as usize)
            {
                self.nodes[id as usize] = Node::Forward { index, target };
                self.forward.swap_remove(i);
                continue;
            }
            i += 1;
        }
    }

    fn parse_template_arg(&mut self) -> Option<Id> {
        match self.peek()? {
            b'X' => {
                self.pos += 1;
                let e = self.parse_expr()?;
                self.expect(b'E')?;
                Some(e)
            }
            // `I…E` is the argument pack of older compilers.
            b'J' | b'I' => {
                self.pos += 1;
                self.enter()?;
                let mark = self.stack.len();
                let mut ok = true;
                while !self.eat(b'E') {
                    match self.parse_template_arg() {
                        Some(arg) => self.stack.push(arg),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                self.leave();
                let list = self.finish_list(mark);
                if !ok {
                    return None;
                }
                self.make(Node::Pack(list))
            }
            b'L' => self.parse_expr_primary(),
            _ => self.parse_type(),
        }
    }

    // ---- types ----------------------------------------------------------------------------

    fn cv_qualifiers(&mut self) -> u8 {
        let mut cv = 0;
        if self.eat(b'r') {
            cv |= CV_RESTRICT;
        }
        if self.eat(b'V') {
            cv |= CV_VOLATILE;
        }
        if self.eat(b'K') {
            cv |= CV_CONST;
        }
        cv
    }

    fn parse_type(&mut self) -> Option<Id> {
        self.enter()?;
        let result = self.parse_type_inner();
        self.leave();
        result
    }

    fn builtin(c: u8) -> Option<&'static str> {
        Some(match c {
            b'v' => "void",
            b'w' => "wchar_t",
            b'b' => "bool",
            b'c' => "char",
            b'a' => "signed char",
            b'h' => "unsigned char",
            b's' => "short",
            b't' => "unsigned short",
            b'i' => "int",
            b'j' => "unsigned int",
            b'l' => "long",
            b'm' => "unsigned long",
            b'x' => "long long",
            b'y' => "unsigned long long",
            b'n' => "__int128",
            b'o' => "unsigned __int128",
            b'f' => "float",
            b'd' => "double",
            b'e' => "long double",
            b'g' => "__float128",
            b'z' => "...",
            _ => return None,
        })
    }

    fn parse_type_inner(&mut self) -> Option<Id> {
        let c = self.peek()?;
        if let Some(text) = Self::builtin(c) {
            self.pos += 1;
            return self.make(Node::Text(text));
        }
        let result = match c {
            b'r' | b'V' | b'K' => {
                let cv = self.cv_qualifiers();
                // A qualified function type is one type (one substitution candidate).
                if self.peek() == Some(b'F')
                    || (self.peek() == Some(b'D')
                        && matches!(self.peek_at(1), Some(b'x' | b'o' | b'O' | b'w')))
                {
                    let f = self.parse_function_type(cv)?;
                    self.subs.push(f);
                    return Some(f);
                }
                let inner = self.parse_type()?;
                // The qualifiers of a function type are its own (`void () const`).
                if let Node::FunctionType { ret, params, ref_q, noexcept, .. } = self.node(inner) {
                    self.make(Node::FunctionType { ret, params, cv, ref_q, noexcept })?
                } else {
                    self.make(Node::Qualified { inner, cv })?
                }
            }
            b'U' => {
                self.pos += 1;
                let name = self.source_span()?;
                if self.peek() == Some(b'I') {
                    return None;
                }
                let inner = self.parse_type()?;
                self.make(Node::Vendor { inner, name })?
            }
            b'u' => {
                self.pos += 1;
                let span = self.source_span()?;
                self.make(Node::Source(span))?
            }
            b'D' => return self.parse_d_type(),
            b'F' => self.parse_function_type(0)?,
            b'A' => self.parse_array_type()?,
            b'M' => {
                self.pos += 1;
                let class = self.parse_type()?;
                let member = self.parse_type()?;
                self.make(Node::PtrMem { class, member })?
            }
            b'T' => match self.peek_at(1)? {
                b's' | b'u' | b'e' => {
                    let keyword = match self.peek_at(1)? {
                        b's' => "struct",
                        b'u' => "union",
                        _ => "enum",
                    };
                    self.pos += 2;
                    let name = self.parse_name(None)?;
                    self.make(Node::Elaborated { keyword, name })?
                }
                _ => {
                    let param = self.parse_template_param()?;
                    // <template-template-param> <template-args>; in a conversion operator's
                    // type the arguments belong to the operator.
                    if self.peek() == Some(b'I') && !self.permit_forward {
                        self.subs.push(param);
                        let args = self.parse_template_args(false)?;
                        self.make(Node::Template { name: param, args })?
                    } else {
                        param
                    }
                }
            },
            b'P' => {
                self.pos += 1;
                let inner = self.parse_type()?;
                self.make(Node::Pointer(inner))?
            }
            b'R' => {
                self.pos += 1;
                let inner = self.parse_type()?;
                self.make(Node::LRef(inner))?
            }
            b'O' => {
                self.pos += 1;
                let inner = self.parse_type()?;
                self.make(Node::RRef(inner))?
            }
            b'C' => {
                self.pos += 1;
                let inner = self.parse_type()?;
                self.make(Node::Postfixed { inner, text: " _Complex" })?
            }
            b'G' => {
                self.pos += 1;
                let inner = self.parse_type()?;
                self.make(Node::Postfixed { inner, text: " _Imaginary" })?
            }
            b'S' if self.peek_at(1) != Some(b't') => {
                let sub = self.parse_substitution()?;
                if self.peek() == Some(b'I') && !self.permit_forward {
                    let args = self.parse_template_args(false)?;
                    self.make(Node::Template { name: sub, args })?
                } else {
                    // A bare substitution is not a new candidate.
                    return Some(sub);
                }
            }
            b'0'..=b'9' | b'N' | b'Z' | b'S' => self.parse_name(None)?,
            _ => return None,
        };
        self.subs.push(result);
        Some(result)
    }

    /// The `D` types: builtins, `Dp`, `Dt`/`DT`, `Dv`, `Dx`/`Do`/`DO`/`Dw` function types.
    fn parse_d_type(&mut self) -> Option<Id> {
        let c = self.peek_at(1)?;
        let text = match c {
            b'd' => Some("decimal64"),
            b'e' => Some("decimal128"),
            b'f' => Some("decimal32"),
            b'h' => Some("half"),
            b'i' => Some("char32_t"),
            b's' => Some("char16_t"),
            b'u' => Some("char8_t"),
            b'a' => Some("auto"),
            b'c' => Some("decltype(auto)"),
            b'n' => Some("decltype(nullptr)"),
            _ => None,
        };
        if let Some(text) = text {
            self.pos += 2;
            return self.make(Node::Text(text));
        }
        let result = match c {
            b'F' => {
                self.pos += 2;
                let bits = self.number()?;
                let text = match (bits, self.peek()) {
                    (16, Some(b'b')) => {
                        self.pos += 1;
                        "std::bfloat16_t"
                    }
                    (16, _) => "_Float16",
                    (32, _) => "_Float32",
                    (64, _) => "_Float64",
                    (128, _) => "_Float128",
                    _ => return None,
                };
                if self.peek() == Some(b'x') {
                    return None;
                }
                self.expect(b'_')?;
                return self.make(Node::Text(text));
            }
            b'p' => {
                self.pos += 2;
                let inner = self.parse_type()?;
                self.make(Node::PackExpansion(inner))?
            }
            b't' | b'T' => self.parse_decltype()?,
            b'v' => {
                self.pos += 2;
                let dim = if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    let (span, _) = self.number_span()?;
                    self.make(Node::Source(span))?
                } else {
                    self.expect(b'_')?;
                    let e = self.parse_expr()?;
                    return {
                        self.expect(b'_')?;
                        let elem = self.parse_type()?;
                        let v = self.make(Node::Vector { elem, dim: e })?;
                        self.subs.push(v);
                        Some(v)
                    };
                };
                self.expect(b'_')?;
                let elem = self.parse_type()?;
                self.make(Node::Vector { elem, dim })?
            }
            b'x' | b'o' | b'O' | b'w' => self.parse_function_type(0)?,
            _ => return None,
        };
        self.subs.push(result);
        Some(result)
    }

    fn parse_decltype(&mut self) -> Option<Id> {
        self.expect(b'D')?;
        if !self.eat(b't') && !self.eat(b'T') {
            return None;
        }
        let e = self.parse_expr()?;
        self.expect(b'E')?;
        self.make(Node::Decltype(e))
    }

    fn parse_function_type(&mut self, cv: u8) -> Option<Id> {
        let mut noexcept = false;
        if self.eat_str(b"Do") {
            noexcept = true;
        } else if self.eat_str(b"DO") {
            self.parse_expr()?;
            self.expect(b'E')?;
            noexcept = true;
        } else if self.eat_str(b"Dw") {
            // Dynamic exception specifications are not printed.
            while !self.eat(b'E') {
                self.parse_type()?;
            }
        }
        self.eat_str(b"Dx");
        self.expect(b'F')?;
        self.eat(b'Y');
        let ret = self.parse_type()?;
        let mark = self.stack.len();
        let mut ref_q = REF_NONE;
        loop {
            if self.eat(b'E') {
                break;
            }
            if self.eat(b'v') {
                continue;
            }
            if self.eat_str(b"RE") {
                ref_q = REF_L;
                break;
            }
            if self.eat_str(b"OE") {
                ref_q = REF_R;
                break;
            }
            match self.parse_type() {
                Some(t) => self.stack.push(t),
                None => {
                    self.stack.truncate(mark);
                    return None;
                }
            }
        }
        let params = self.finish_list(mark);
        self.make(Node::FunctionType { ret, params, cv, ref_q, noexcept })
    }

    fn parse_array_type(&mut self) -> Option<Id> {
        self.expect(b'A')?;
        let dim = if self.peek().is_some_and(|c| c.is_ascii_digit()) {
            let (span, _) = self.number_span()?;
            self.make(Node::Source(span))?
        } else if self.peek() == Some(b'_') {
            NONE
        } else {
            self.parse_expr()?
        };
        self.expect(b'_')?;
        let elem = self.parse_type()?;
        self.make(Node::Array { elem, dim })
    }

    // ---- expressions ----------------------------------------------------------------------

    fn parse_expr_primary(&mut self) -> Option<Id> {
        self.expect(b'L')?;
        if self.peek() == Some(b'_') && self.peek_at(1) == Some(b'Z') {
            self.pos += 2;
            let e = self.parse_encoding()?;
            self.expect(b'E')?;
            return Some(e);
        }
        if self.peek() == Some(b'Z') {
            self.pos += 1;
            let e = self.parse_encoding()?;
            self.expect(b'E')?;
            return Some(e);
        }
        if self.eat_str(b"Dn") {
            self.eat(b'0');
            self.expect(b'E')?;
            return self.make(Node::Text("nullptr"));
        }
        if self.peek() == Some(b'b')
            && matches!(self.peek_at(1), Some(b'0' | b'1'))
            && self.peek_at(2) == Some(b'E')
        {
            let value = self.peek_at(1) == Some(b'1');
            self.pos += 3;
            return self.make(Node::Bool(value));
        }
        let ty = self.parse_type()?;
        // Floating-point literals are hex digits; strings (`LA3_KcE`) have no value.
        let start = self.pos;
        let negative = self.eat(b'n');
        let value_start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric()) && self.peek() != Some(b'E') {
            self.pos += 1;
        }
        let value = Span { start: value_start as u32, len: (self.pos - value_start) as u32 };
        let _ = start;
        self.expect(b'E')?;
        self.make(Node::Literal { ty, value, negative })
    }

    fn parse_expr(&mut self) -> Option<Id> {
        self.enter()?;
        let result = self.parse_expr_inner();
        self.leave();
        result
    }

    /// Expressions up to `E`, into a list.
    fn parse_exprs_until_e(&mut self) -> Option<List> {
        let mark = self.stack.len();
        while !self.eat(b'E') {
            match self.parse_expr() {
                Some(e) => self.stack.push(e),
                None => {
                    self.stack.truncate(mark);
                    return None;
                }
            }
        }
        Some(self.finish_list(mark))
    }

    fn parse_expr_inner(&mut self) -> Option<Id> {
        let a = self.peek()?;
        let b = self.peek_at(1).unwrap_or(0);
        match (a, b) {
            (b'L', _) => return self.parse_expr_primary(),
            (b'T', _) => return self.parse_template_param(),
            (b'f', b'p') => {
                self.pos += 2;
                self.cv_qualifiers();
                let index = if self.eat(b'_') {
                    1
                } else {
                    let n = self.number()? + 2;
                    self.expect(b'_')?;
                    n
                };
                return self.make(Node::Param(index));
            }
            (b'f', b'L') if self.peek_at(2).is_some_and(|c| c.is_ascii_digit()) => {
                self.pos += 2;
                self.number()?;
                self.expect(b'p')?;
                self.cv_qualifiers();
                let index = if self.eat(b'_') {
                    1
                } else {
                    let n = self.number()? + 2;
                    self.expect(b'_')?;
                    n
                };
                return self.make(Node::Param(index));
            }
            (b'f', b'l' | b'r' | b'L' | b'R') => {
                let left = matches!(b, b'l' | b'L');
                let binary = matches!(b, b'L' | b'R');
                self.pos += 2;
                let op = find_op(self.peek()?, self.peek_at(1)?)?;
                self.pos += 2;
                let first = self.parse_expr()?;
                let second = if binary { self.parse_expr()? } else { NONE };
                return self.make(Node::Fold { op, left, a: first, b: second });
            }
            (b'g', b's') => {
                self.pos += 2;
                let e = self.parse_expr()?;
                return self.make(Node::Global(e));
            }
            (b's', b'r') => return self.parse_unresolved_name(),
            (b's', b'Z') => {
                self.pos += 2;
                let e =
                    if self.peek() == Some(b'T') { self.parse_template_param()? } else { self.parse_expr()? };
                return self.make(Node::SizeofPack(e));
            }
            (b's', b'P') => {
                self.pos += 2;
                let args = self.parse_exprs_until_e()?;
                let pack = self.make(Node::Pack(args))?;
                return self.make(Node::SizeofPack(pack));
            }
            (b's', b'p') => {
                self.pos += 2;
                let e = self.parse_expr()?;
                return self.make(Node::ExpandExpr(e));
            }
            (b't', b'w') => {
                self.pos += 2;
                let e = self.parse_expr()?;
                return self.make(Node::Throw(e));
            }
            (b't', b'r') => {
                self.pos += 2;
                return self.make(Node::Throw(NONE));
            }
            (b'n', b'x') => {
                self.pos += 2;
                let e = self.parse_expr()?;
                return self.make(Node::Noexcept(e));
            }
            (b't', b'l') => {
                self.pos += 2;
                let ty = self.parse_type()?;
                let args = self.parse_exprs_until_e()?;
                return self.make(Node::InitList { ty, args });
            }
            (b'i', b'l') => {
                self.pos += 2;
                let args = self.parse_exprs_until_e()?;
                return self.make(Node::InitList { ty: NONE, args });
            }
            (b'c', b'v') => {
                self.pos += 2;
                let ty = self.parse_type()?;
                let mark = self.stack.len();
                if self.eat(b'_') {
                    let args = self.parse_exprs_until_e()?;
                    return self.make(Node::Cast { ty, args });
                }
                let e = self.parse_expr()?;
                self.stack.push(e);
                let args = self.finish_list(mark);
                return self.make(Node::Cast { ty, args });
            }
            (b'd', b't') | (b'p', b't') => {
                self.pos += 2;
                let e = self.parse_expr()?;
                let name = self.parse_unresolved_base_name()?;
                return self.make(Node::Member { e, arrow: b == b't' && a == b'p', name });
            }
            (b'c', b'l') => {
                self.pos += 2;
                let f = self.parse_expr()?;
                let args = self.parse_exprs_until_e()?;
                return self.make(Node::Call { f, args });
            }
            (b'n', b'w' | b'a') | (b'd', b'l' | b'a') | (b'm', b'c') | (b's', b'o') | (b'u', _) => {
                return None;
            }
            _ => {}
        }
        // Operators by code, and the unresolved names.
        let Some(index) = find_op(a, b) else {
            return if a.is_ascii_digit() || matches!(a, b'o' | b'd') {
                self.parse_unresolved_base_name()
            } else {
                None
            };
        };
        self.pos += 2;
        let op = op_at(index);
        match op.arity {
            Arity::Binary => {
                let l = self.parse_expr()?;
                let r = self.parse_expr()?;
                self.make(Node::Binary { op: index, l, r })
            }
            Arity::Prefix => {
                let e = self.parse_expr()?;
                self.make(Node::Unary { op: index, e })
            }
            Arity::Increment => {
                if self.eat(b'_') {
                    let e = self.parse_expr()?;
                    self.make(Node::Unary { op: index, e })
                } else {
                    let e = self.parse_expr()?;
                    self.make(Node::Postfix { op: index, e })
                }
            }
            Arity::Index => {
                let a = self.parse_expr()?;
                let b = self.parse_expr()?;
                self.make(Node::Index { a, b })
            }
            Arity::Cond => {
                let c = self.parse_expr()?;
                let t = self.parse_expr()?;
                let f = self.parse_expr()?;
                self.make(Node::Cond { c, t, f })
            }
            Arity::NamedCast => {
                let ty = self.parse_type()?;
                let e = self.parse_expr()?;
                self.make(Node::NamedCast { op: index, ty, e })
            }
            Arity::OfType => {
                let e = self.parse_type()?;
                self.make(Node::OfOperand { op: index, e })
            }
            Arity::OfExpr => {
                let e = self.parse_expr()?;
                self.make(Node::OfOperand { op: index, e })
            }
            _ => None,
        }
    }

    /// `sr <unresolved-type> [<template-args>] <base-unresolved-name>`, `srN <type> <qualifier>+
    /// E <base>`, `sr <qualifier>+ E <base>` (gs handled by the caller).
    fn parse_unresolved_name(&mut self) -> Option<Id> {
        self.pos += 2;
        if self.eat(b'N') {
            let mut so_far = self.parse_unresolved_type()?;
            if self.peek() == Some(b'I') {
                let args = self.parse_template_args(false)?;
                so_far = self.make(Node::Template { name: so_far, args })?;
            }
            while !self.eat(b'E') {
                let q = self.parse_simple_id()?;
                so_far = self.make(Node::Nested { prefix: so_far, name: q })?;
            }
            let base = self.parse_unresolved_base_name()?;
            return self.make(Node::Nested { prefix: so_far, name: base });
        }
        if self.peek().is_some_and(|c| c.is_ascii_digit()) {
            let mut so_far = self.parse_simple_id()?;
            while !self.eat(b'E') {
                let q = self.parse_simple_id()?;
                so_far = self.make(Node::Nested { prefix: so_far, name: q })?;
            }
            let base = self.parse_unresolved_base_name()?;
            return self.make(Node::Nested { prefix: so_far, name: base });
        }
        // `sr <type> <base>`: any type, as `c++filt` reads it (`srSt9__is_charIT_E7__value`).
        let ty = self.parse_type()?;
        let base = self.parse_unresolved_base_name()?;
        self.make(Node::Nested { prefix: ty, name: base })
    }

    fn parse_unresolved_type(&mut self) -> Option<Id> {
        match self.peek()? {
            b'T' => {
                let p = self.parse_template_param()?;
                self.subs.push(p);
                Some(p)
            }
            b'D' => {
                let d = self.parse_decltype()?;
                self.subs.push(d);
                Some(d)
            }
            b'S' => self.parse_substitution(),
            _ => None,
        }
    }

    fn parse_simple_id(&mut self) -> Option<Id> {
        let name = self.parse_source_name()?;
        if self.peek() == Some(b'I') {
            let args = self.parse_template_args(false)?;
            return self.make(Node::Template { name, args });
        }
        Some(name)
    }

    fn parse_unresolved_base_name(&mut self) -> Option<Id> {
        if self.peek().is_some_and(|c| c.is_ascii_digit()) {
            return self.parse_simple_id();
        }
        if self.eat_str(b"dn") {
            let class = if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.parse_simple_id()?
            } else {
                self.parse_unresolved_type()?
            };
            return self.make(Node::Dtor { class, variant: b'1' });
        }
        self.eat_str(b"on");
        let name = self.parse_operator_name(None)?;
        if self.peek() == Some(b'I') {
            let args = self.parse_template_args(false)?;
            return self.make(Node::Template { name, args });
        }
        Some(name)
    }
}

// ---- printing -----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// As `c++filt` prints it.
    Full,
    /// Name only: no parameters, no return type, no ABI tags, long template arguments
    /// abbreviated.
    Short,
}

/// Longest full form kept, in bytes.
const MAX_FULL: usize = 4096;
/// Longest short form kept, in bytes.
const MAX_SHORT: usize = 1024;
/// Template arguments longer than this print as `<…>` in the short form.
const SHORT_TEMPLATE_ARGS: usize = 40;

/// The printer stopped: the output budget, the visit budget or the depth was exceeded, or the
/// tree is not printable (an unresolved forward reference, non-UTF-8 input).
struct Stop;

type R = Result<(), Stop>;

struct Printer<'a> {
    it: &'a Itanium,
    out: &'a mut String,
    mode: Mode,
    limit: usize,
    depth: u32,
    visits: u32,
    /// The output budget was exceeded (the output is cut, not wrong).
    truncated: bool,
    /// The element of the pack being expanded.
    pack_index: Option<usize>,
    /// The template arguments of the function templates being printed, innermost last.
    scopes: [List; MAX_SCOPES],
    scope_count: usize,
    /// Printing a lambda's parameters: template parameters print as `auto:N`.
    in_lambda: bool,
    /// The last list printed ended with an empty pack whose separator was taken back (then
    /// `c++filt` does not separate the closing `>`).
    dropped_separator: bool,
    /// The function whose parameter list is wanted, and where the output has it.
    capture: Id,
    captured: Option<(usize, usize)>,
    captured_name: Option<(usize, usize)>,
    /// Where the output has the arguments of each template printed (first occurrence).
    spans: Option<&'a mut Vec<(Id, u32, u32)>>,
}

/// Nesting of function-template scopes followed by the printer (deeper ones fall back to what
/// the parser saw).
const MAX_SCOPES: usize = 16;

impl<'a> Printer<'a> {
    fn new(it: &'a Itanium, out: &'a mut String, mode: Mode) -> Printer<'a> {
        let limit = match mode {
            Mode::Full => MAX_FULL,
            Mode::Short => MAX_SHORT,
        };
        out.clear();
        Printer {
            it,
            out,
            mode,
            limit,
            depth: 0,
            visits: 0,
            truncated: false,
            pack_index: None,
            scopes: [List::default(); MAX_SCOPES],
            scope_count: 0,
            in_lambda: false,
            dropped_separator: false,
            capture: NONE,
            captured: None,
            captured_name: None,
            spans: None,
        }
    }

    fn push(&mut self, text: &str) -> R {
        if self.out.len() + text.len() > self.limit {
            // Cut at a character boundary.
            let room = self.limit.saturating_sub(self.out.len());
            let mut end = room.min(text.len());
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            self.out.push_str(&text[..end]);
            self.truncated = true;
            return Err(Stop);
        }
        self.out.push_str(text);
        Ok(())
    }

    fn push_number(&mut self, n: u32) -> R {
        let mut buf = [0u8; 10];
        let mut i = buf.len();
        let mut n = n;
        loop {
            i -= 1;
            buf[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        self.push(std::str::from_utf8(&buf[i..]).unwrap_or("0"))
    }

    fn span(&mut self, span: Span) -> R {
        let bytes = self.it.input.get(span.start as usize..(span.start + span.len) as usize).ok_or(Stop)?;
        let text = std::str::from_utf8(bytes).map_err(|_| Stop)?;
        self.push(text)
    }

    fn enter(&mut self) -> R {
        self.depth += 1;
        self.visits += 1;
        if self.depth > MAX_DEPTH || self.visits > MAX_VISITS { Err(Stop) } else { Ok(()) }
    }

    /// The node `id` stands for: through forward references and, while a pack is expanded,
    /// to the pack's current element.
    fn resolve(&self, mut id: Id) -> Id {
        for _ in 0..MAX_DEPTH {
            match self.it.node(id) {
                Node::TParam { .. } | Node::Forward { .. } => match self.param_value(id) {
                    Some(target) => id = target,
                    None => return id,
                },
                _ => return id,
            }
        }
        id
    }

    /// The type behind qualifiers, forward references and the current pack element.
    fn unqualified(&self, id: Id) -> Node {
        let mut id = id;
        for _ in 0..MAX_DEPTH {
            id = self.resolve(id);
            match self.it.node(id) {
                Node::Qualified { inner, .. } => id = inner,
                node => return node,
            }
        }
        Node::Text("")
    }

    /// The argument a template parameter (or a forward reference) stands for.
    fn param_target(&self, id: Id) -> Option<Id> {
        match self.it.node(id) {
            Node::TParam { index, parsed } => {
                if self.scope_count > 0 {
                    let scope = self.scopes[self.scope_count - 1];
                    self.it.items(scope).get(index as usize).copied()
                } else if parsed != NONE {
                    Some(parsed)
                } else {
                    None
                }
            }
            Node::Forward { target, .. } if target != NONE => Some(target),
            _ => None,
        }
    }

    /// What a template parameter stands for here: its argument, or, while a pack expansion
    /// prints its `i`th element, the `i`th element of an argument pack.
    fn param_value(&self, id: Id) -> Option<Id> {
        let mut target = self.param_target(id)?;
        for _ in 0..MAX_DEPTH {
            match self.it.node(target) {
                Node::Forward { .. } | Node::TParam { .. } if target != id => {
                    target = self.param_target(target)?
                }
                _ => break,
            }
        }
        match (self.it.node(target), self.pack_index) {
            (Node::Pack(list), Some(i)) => self.it.items(list).get(i).copied(),
            _ => Some(target),
        }
    }

    /// Runs `f` with the template arguments of the function named `name` (when it is a
    /// template) as the scope of `T_`.
    fn in_scope(&mut self, name: Id, f: impl FnOnce(&mut Self) -> R) -> R {
        // The function of a local name is its entity (`f()::{lambda}::operator()<T>`).
        let mut name = name;
        for _ in 0..MAX_DEPTH {
            match self.it.node(name) {
                Node::Local { entity, .. } => name = entity,
                _ => break,
            }
        }
        let pushed = match self.it.node(name) {
            Node::Template { args, .. } if self.scope_count < MAX_SCOPES => {
                self.scopes[self.scope_count] = args;
                self.scope_count += 1;
                true
            }
            _ => false,
        };
        let result = f(self);
        if pushed {
            self.scope_count -= 1;
        }
        result
    }

    fn has_array(&self, id: Id) -> bool {
        matches!(self.unqualified(id), Node::Array { .. })
    }

    fn has_function(&self, id: Id) -> bool {
        matches!(self.unqualified(id), Node::FunctionType { .. } | Node::Function { .. })
    }

    /// Whether the type prints something after the name (`[10]`, `(int)`).
    fn has_right(&self, id: Id) -> bool {
        let mut id = id;
        for _ in 0..MAX_DEPTH {
            id = self.resolve(id);
            match self.it.node(id) {
                Node::Array { .. } | Node::FunctionType { .. } => return true,
                Node::Pointer(p) | Node::LRef(p) | Node::RRef(p) => id = p,
                Node::Qualified { inner, .. } => id = inner,
                Node::PtrMem { member, .. } => id = member,
                _ => return false,
            }
        }
        false
    }

    fn print(&mut self, id: Id) -> R {
        self.left(id)?;
        self.right(id)
    }

    /// The short form of a demangled name (`Rect::area`).
    fn print_short(&mut self, id: Id) -> R {
        self.print(id)
    }

    fn list(&mut self, list: List, separator: &str) -> R {
        let mut first = true;
        let mut dropped = false;
        for &item in self.it.items(list) {
            let before = self.out.len();
            if !first {
                self.push(separator)?;
            }
            let after_separator = self.out.len();
            self.print(item)?;
            dropped = false;
            if self.out.len() == after_separator && !first {
                // An empty pack: no separator for it.
                self.out.truncate(before);
                dropped = true;
            } else if self.out.len() > after_separator {
                first = false;
            }
        }
        self.dropped_separator = dropped;
        Ok(())
    }

    /// `<args>`; returns where the list is in the output. The short form stops printing
    /// arguments as soon as they are too long for it.
    fn template_args(&mut self, args: List) -> Result<(usize, usize), Stop> {
        if self.out.ends_with('<') {
            self.push(" ")?;
        }
        let open = self.out.len();
        self.push("<")?;
        let (saved_limit, saved_truncated) = (self.limit, self.truncated);
        let bound = open + SHORT_TEMPLATE_ARGS + 3;
        if self.mode == Mode::Short {
            self.limit = self.limit.min(bound);
        }
        let printed = self.list(args, ", ");
        self.limit = saved_limit;
        let end = self.out.len();
        if printed.is_err()
            && self.mode == Mode::Short
            && !saved_truncated
            && bound < saved_limit
            && self.truncated
        {
            self.truncated = false;
            self.out.truncate(open);
            self.push("<\u{2026}>")?;
            return Ok((open + 1, open + 1));
        }
        printed?;
        if self.out.ends_with('>') && !self.dropped_separator {
            self.push(" ")?;
        }
        self.push(">")?;
        if self.mode == Mode::Short && self.out.len() - open > SHORT_TEMPLATE_ARGS + 2 {
            self.out.truncate(open);
            self.push("<\u{2026}>")?;
        }
        Ok((open + 1, end))
    }

    fn quals(&mut self, cv: u8) -> R {
        if cv & CV_CONST != 0 {
            self.push(" const")?;
        }
        if cv & CV_VOLATILE != 0 {
            self.push(" volatile")?;
        }
        if cv & CV_RESTRICT != 0 {
            self.push(" restrict")?;
        }
        Ok(())
    }

    fn ref_qual(&mut self, ref_q: u8) -> R {
        match ref_q {
            REF_L => self.push(" &"),
            REF_R => self.push(" &&"),
            _ => Ok(()),
        }
    }

    /// The unqualified name of a class, for its constructors and destructor.
    fn base_name(&mut self, id: Id) -> R {
        let id = self.resolve(id);
        match self.it.node(id) {
            Node::Nested { name, .. } | Node::Template { name, .. } | Node::AbiTag { name, .. } => {
                self.base_name(name)
            }
            Node::Std(s) => self.push(s.base()),
            _ => self.print(id),
        }
    }

    fn operator(&mut self, index: u8) -> R {
        let text = op_at(index).text;
        self.push("operator")?;
        if text.starts_with(|c: char| c.is_ascii_alphabetic()) {
            self.push(" ")?;
        }
        self.push(text.trim_end())
    }

    /// A function's encoding without its return type (inside a local name).
    fn encoding_without_return(&mut self, id: Id) -> R {
        match self.it.node(id) {
            Node::Function { name, params, cv, ref_q, .. } => self.in_scope(name, |p| {
                p.print(name)?;
                if p.mode == Mode::Full {
                    p.function_params(params)?;
                    p.quals(cv)?;
                    p.ref_qual(ref_q)?;
                }
                Ok(())
            }),
            _ => self.print(id),
        }
    }

    fn function_params(&mut self, params: List) -> R {
        self.push("(")?;
        self.list(params, ", ")?;
        self.push(")")
    }

    /// The first pack a pack expansion's pattern contains: its number of elements.
    fn pack_size(&self, id: Id, budget: &mut u32) -> Option<usize> {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let node = self.it.node(id);
        let child =
            |p: &Printer<'_>, c: Id, budget: &mut u32| if c == NONE { None } else { p.pack_size(c, budget) };
        match node {
            // Only a parameter pack is expanded (an argument pack written in the pattern is not).
            Node::TParam { .. } | Node::Forward { .. } => {
                let mut target = self.param_target(id)?;
                for _ in 0..MAX_DEPTH {
                    match self.it.node(target) {
                        Node::Forward { .. } | Node::TParam { .. } if target != id => {
                            target = self.param_target(target)?
                        }
                        _ => break,
                    }
                }
                match self.it.node(target) {
                    Node::Pack(list) => Some(list.len as usize),
                    _ => None,
                }
            }
            Node::Pointer(c)
            | Node::LRef(c)
            | Node::RRef(c)
            | Node::Qualified { inner: c, .. }
            | Node::Vendor { inner: c, .. }
            | Node::Postfixed { inner: c, .. }
            | Node::Decltype(c)
            | Node::ExpandExpr(c)
            | Node::Unary { e: c, .. }
            | Node::Postfix { e: c, .. }
            | Node::OfOperand { e: c, .. }
            | Node::Global(c)
            | Node::Noexcept(c) => child(self, c, budget),
            Node::Array { elem, dim } | Node::Vector { elem, dim } => {
                child(self, elem, budget).or_else(|| child(self, dim, budget))
            }
            Node::PtrMem { class, member } => {
                child(self, class, budget).or_else(|| child(self, member, budget))
            }
            Node::Binary { l, r, .. } => child(self, l, budget).or_else(|| child(self, r, budget)),
            Node::Member { e, name, .. } => child(self, e, budget).or_else(|| child(self, name, budget)),
            Node::Template { name, args } => child(self, name, budget)
                .or_else(|| self.it.items(args).iter().find_map(|&a| child(self, a, budget))),
            Node::FunctionType { ret, params, .. } => child(self, ret, budget)
                .or_else(|| self.it.items(params).iter().find_map(|&a| child(self, a, budget))),
            Node::Call { f, args } => child(self, f, budget)
                .or_else(|| self.it.items(args).iter().find_map(|&a| child(self, a, budget))),
            Node::Cast { ty, args } | Node::InitList { ty, args } => child(self, ty, budget)
                .or_else(|| self.it.items(args).iter().find_map(|&a| child(self, a, budget))),
            Node::NamedCast { ty, e, .. } => child(self, ty, budget).or_else(|| child(self, e, budget)),
            Node::Nested { prefix, name } => {
                child(self, prefix, budget).or_else(|| child(self, name, budget))
            }
            _ => None,
        }
    }

    /// A pack expansion: the pattern once per element of the pack it names, else (unknown
    /// pack, a lambda's signature) the pattern and `...`.
    fn expansion(&mut self, pattern: Id, expression: bool) -> R {
        let mut budget = 4096;
        let size = if self.in_lambda { None } else { self.pack_size(pattern, &mut budget) };
        match size {
            Some(n) => {
                let saved = self.pack_index;
                for i in 0..n {
                    if i > 0 {
                        self.push(", ")?;
                    }
                    self.pack_index = Some(i);
                    self.print(pattern)?;
                }
                self.pack_index = saved;
                Ok(())
            }
            None if expression || self.in_lambda => {
                self.push("(")?;
                self.print(pattern)?;
                self.push(")...")
            }
            None => {
                self.print(pattern)?;
                self.push("...")
            }
        }
    }

    /// An operand of an operator: parenthesised unless it is a name or a parameter.
    fn subexpr(&mut self, id: Id) -> R {
        let simple = matches!(
            self.it.node(self.resolve(id)),
            Node::Source(_) | Node::Nested { .. } | Node::Param(_) | Node::InitList { .. } | Node::Text(_)
        );
        if !simple {
            self.push("(")?;
        }
        self.print(id)?;
        if !simple {
            self.push(")")?;
        }
        Ok(())
    }

    fn literal(&mut self, ty: Id, value: Span, negative: bool) -> R {
        let suffix = match self.it.node(self.resolve(ty)) {
            Node::Text("int") => Some(""),
            Node::Text("unsigned int") => Some("u"),
            Node::Text("long") => Some("l"),
            Node::Text("unsigned long") => Some("ul"),
            Node::Text("long long") => Some("ll"),
            Node::Text("unsigned long long") => Some("ull"),
            _ => None,
        };
        match suffix {
            Some(suffix) => {
                if negative {
                    self.push("-")?;
                }
                self.span(value)?;
                self.push(suffix)
            }
            None => {
                self.push("(")?;
                self.print(ty)?;
                self.push(")")?;
                if negative {
                    self.push("-")?;
                }
                self.span(value)
            }
        }
    }

    fn left(&mut self, id: Id) -> R {
        self.enter()?;
        let result = self.left_inner(id);
        self.depth -= 1;
        result
    }

    fn left_inner(&mut self, id: Id) -> R {
        let full = self.mode == Mode::Full;
        match self.it.node(id) {
            Node::Source(span) => self.span(span),
            Node::Text(text) => self.push(text),
            Node::Std(s) => self.push(if full { s.text() } else { s.short() }),
            Node::Nested { prefix, name } => {
                self.print(prefix)?;
                self.push("::")?;
                self.print(name)
            }
            Node::Template { name, args } => {
                self.print(name)?;
                let (start, end) = self.template_args(args)?;
                if let Some(spans) = self.spans.as_deref_mut()
                    && !spans.iter().any(|s| s.0 == id)
                {
                    spans.push((id, start as u32, end as u32));
                }
                Ok(())
            }
            Node::AbiTag { name, tag } => {
                self.print(name)?;
                if full {
                    self.push("[abi:")?;
                    self.span(tag)?;
                    self.push("]")?;
                }
                Ok(())
            }
            Node::Ctor { class, .. } => self.base_name(class),
            Node::Dtor { class, .. } => {
                self.push("~")?;
                self.base_name(class)
            }
            Node::Operator(index) => self.operator(index),
            Node::Conversion(ty) => {
                self.push("operator ")?;
                self.print(ty)
            }
            Node::LiteralOperator(span) => {
                self.push("operator\"\" ")?;
                self.span(span)
            }
            Node::VendorOperator(span) => {
                self.push("operator ")?;
                self.span(span)
            }
            Node::Lambda { params, number } => {
                if full {
                    self.push("{lambda")?;
                    let saved = self.in_lambda;
                    self.in_lambda = true;
                    let result = self.function_params(params);
                    self.in_lambda = saved;
                    result?;
                } else {
                    self.push("{lambda")?;
                }
                self.push("#")?;
                self.push_number(number)?;
                self.push("}")
            }
            Node::Unnamed(number) => {
                self.push("{unnamed type#")?;
                self.push_number(number)?;
                self.push("}")
            }
            Node::Binding(list) => {
                self.push("[")?;
                self.list(list, ", ")?;
                self.push("]")
            }
            Node::Local { encoding, entity } => {
                self.encoding_without_return(encoding)?;
                self.push("::")?;
                self.print(entity)
            }
            Node::DefaultArg { number, entity } => {
                self.push("{default arg#")?;
                self.push_number(number)?;
                self.push("}::")?;
                self.print(entity)
            }
            Node::StringLiteral => self.push("string literal"),
            Node::Function { name, ret, params, cv, ref_q } => self.in_scope(name, |p| {
                if !full {
                    return p.print(name);
                }
                if ret != NONE {
                    p.left(ret)?;
                    if !p.has_right(ret) {
                        p.push(" ")?;
                    }
                }
                let name_start = p.out.len();
                p.print(name)?;
                let start = p.out.len();
                p.function_params(params)?;
                if id == p.capture {
                    p.captured = Some((start, p.out.len()));
                    p.captured_name = Some((name_start, start));
                }
                if ret != NONE {
                    p.right(ret)?;
                }
                p.quals(cv)?;
                p.ref_qual(ref_q)
            }),
            Node::Special { what, a, b } => {
                self.push(what.prefix())?;
                if let Special::RefTemp(n) = what {
                    self.push_number(n)?;
                    self.push(" for ")?;
                }
                if what == Special::ConstructionVtable {
                    self.print(a)?;
                    self.push("-in-")?;
                    return self.print(b);
                }
                self.print(a)
            }
            Node::CloneSuffix { inner, suffix } => {
                self.print(inner)?;
                self.push(" [clone ")?;
                self.span(suffix)?;
                self.push("]")
            }
            Node::Qualified { inner, cv } => {
                // Qualifiers a template argument already has are printed once (`T const`
                // with `T = int const`).
                let mut cv = cv;
                let mut base = inner;
                for _ in 0..MAX_DEPTH {
                    match self.it.node(self.resolve(base)) {
                        Node::Qualified { inner, cv: more } => {
                            cv |= more;
                            base = inner;
                        }
                        _ => break,
                    }
                }
                self.left(base)?;
                self.quals(cv)
            }
            Node::Vendor { inner, name } => {
                self.left(inner)?;
                self.push(" ")?;
                self.span(name)
            }
            Node::Pointer(pointee) => {
                self.left(pointee)?;
                let array = self.has_array(pointee);
                if array {
                    self.push(" ")?;
                }
                if array || self.has_function(pointee) {
                    self.push("(")?;
                }
                self.push("*")
            }
            Node::LRef(_) | Node::RRef(_) => {
                let (lvalue, target) = self.collapse(id);
                self.left(target)?;
                let array = self.has_array(target);
                if array {
                    self.push(" ")?;
                }
                if array || self.has_function(target) {
                    self.push("(")?;
                }
                self.push(if lvalue { "&" } else { "&&" })
            }
            Node::Postfixed { inner, text } => {
                self.print(inner)?;
                self.push(text)
            }
            Node::FunctionType { ret, .. } => {
                self.left(ret)?;
                // `R (*(A))(B)`: no space inside the declarator, as `c++filt` prints it.
                let declarator = ["(", "(*", "(&", "(&&"].iter().any(|end| self.out.ends_with(end));
                if declarator { Ok(()) } else { self.push(" ") }
            }
            Node::Array { elem, .. } => self.left(elem),
            Node::PtrMem { class, member } => {
                self.left(member)?;
                if self.has_array(member) || self.has_function(member) {
                    self.push("(")?;
                } else {
                    self.push(" ")?;
                }
                self.print(class)?;
                self.push("::*")
            }
            Node::Vector { elem, dim } => {
                self.print(elem)?;
                self.push(" __vector(")?;
                self.print(dim)?;
                self.push(")")
            }
            Node::Elaborated { keyword, name } => {
                self.push(keyword)?;
                self.push(" ")?;
                self.print(name)
            }
            Node::PackExpansion(pattern) => self.expansion(pattern, false),
            Node::Pack(list) => {
                let saved = self.pack_index.take();
                let result = self.list(list, ", ");
                self.pack_index = saved;
                result
            }
            Node::TParam { index, .. } if self.in_lambda => {
                self.push("auto:")?;
                self.push_number(index + 1)
            }
            Node::TParam { .. } | Node::Forward { .. } => match self.param_value(id) {
                Some(target)
                    if !matches!(self.it.node(target), Node::TParam { .. } | Node::Forward { .. }) =>
                {
                    self.left(target)
                }
                _ => Err(Stop),
            },
            Node::Decltype(e) => {
                self.push("decltype (")?;
                self.print(e)?;
                self.push(")")
            }
            Node::Literal { ty, value, negative } => self.literal(ty, value, negative),
            Node::Bool(value) => self.push(if value { "true" } else { "false" }),
            Node::Unary { op, e } => {
                self.push(op_at(op).text)?;
                // `&f`: the address of a function names it without its parameters, unless it is
                // a template or has qualifiers (as `c++filt` prints it).
                if let Node::Function { name, ret: NONE, cv: 0, ref_q: REF_NONE, .. } = self.it.node(e)
                    && op_at(op).code == *b"ad"
                {
                    return self.print(name);
                }
                self.subexpr(e)
            }
            Node::Postfix { op, e } => {
                self.subexpr(e)?;
                self.push(op_at(op).text)
            }
            Node::Binary { op, l, r } => {
                let text = op_at(op).text;
                if text == ">" {
                    self.push("(")?;
                }
                self.subexpr(l)?;
                self.push(text)?;
                self.subexpr(r)?;
                if text == ">" {
                    self.push(")")?;
                }
                Ok(())
            }
            Node::Cond { c, t, f } => {
                self.subexpr(c)?;
                self.push("?")?;
                self.subexpr(t)?;
                self.push(" : ")?;
                self.subexpr(f)
            }
            Node::Call { f, args } => {
                self.subexpr(f)?;
                self.function_params(args)
            }
            Node::Cast { ty, args } => {
                if args.len == 1 {
                    self.push("(")?;
                    self.print(ty)?;
                    self.push(")")?;
                    let e = self.it.items(args)[0];
                    self.subexpr(e)
                } else {
                    self.print(ty)?;
                    self.function_params(args)
                }
            }
            Node::NamedCast { op, ty, e } => {
                self.push(op_at(op).text)?;
                self.push("<")?;
                self.print(ty)?;
                self.push(">(")?;
                self.print(e)?;
                self.push(")")
            }
            Node::OfOperand { op, e } => {
                self.push(op_at(op).text)?;
                self.push("(")?;
                self.print(e)?;
                self.push(")")
            }
            Node::Member { e, arrow, name } => {
                self.subexpr(e)?;
                self.push(if arrow { "->" } else { "." })?;
                self.print(name)
            }
            Node::Index { a, b } => {
                self.subexpr(a)?;
                self.push("[")?;
                self.print(b)?;
                self.push("]")
            }
            Node::Param(n) => {
                self.push("{parm#")?;
                self.push_number(n)?;
                self.push("}")
            }
            Node::SizeofPack(e) => {
                let mut target = e;
                while let Some(next) = self.param_target(target).filter(|&t| t != target) {
                    target = next;
                    if self.visits > MAX_VISITS {
                        return Err(Stop);
                    }
                    self.visits += 1;
                }
                if let Node::Pack(list) = self.it.node(target) {
                    return self.push_number(list.len);
                }
                self.push("sizeof...(")?;
                self.print(e)?;
                self.push(")")
            }
            Node::ExpandExpr(e) => self.expansion(e, true),
            Node::InitList { ty, args } => {
                if ty != NONE {
                    self.print(ty)?;
                }
                self.push("{")?;
                self.list(args, ", ")?;
                self.push("}")
            }
            Node::Throw(e) => {
                self.push("throw")?;
                if e != NONE {
                    self.push(" ")?;
                    self.print(e)?;
                }
                Ok(())
            }
            Node::Noexcept(e) => {
                self.push("noexcept (")?;
                self.print(e)?;
                self.push(")")
            }
            Node::Global(e) => {
                self.push("::")?;
                self.print(e)
            }
            Node::Fold { op, left, a, b } => {
                let text = op_at(op).text;
                self.push("(")?;
                if b != NONE {
                    self.print(a)?;
                    self.push(" ")?;
                    self.push(text)?;
                    self.push(" ... ")?;
                    self.push(text)?;
                    self.push(" ")?;
                    self.print(b)?;
                } else if left {
                    self.push("... ")?;
                    self.push(text)?;
                    self.push(" ")?;
                    self.print(a)?;
                } else {
                    self.print(a)?;
                    self.push(" ")?;
                    self.push(text)?;
                    self.push(" ...")?;
                }
                self.push(")")
            }
        }
    }

    /// Reference collapsing (`T&&` with `T = int&` is `int&`): whether the result is an lvalue
    /// reference, and the type referred to.
    fn collapse(&self, id: Id) -> (bool, Id) {
        let mut lvalue = false;
        let mut current = id;
        for _ in 0..MAX_DEPTH {
            // In a lambda's signature a template parameter is an `auto`, not its argument.
            let node =
                if self.in_lambda { self.it.node(current) } else { self.it.node(self.resolve(current)) };
            match node {
                Node::LRef(inner) => {
                    lvalue = true;
                    current = inner;
                }
                Node::RRef(inner) => current = inner,
                _ => break,
            }
        }
        (lvalue, current)
    }

    fn right(&mut self, id: Id) -> R {
        self.enter()?;
        let result = self.right_inner(id);
        self.depth -= 1;
        result
    }

    fn right_inner(&mut self, id: Id) -> R {
        match self.it.node(id) {
            Node::Qualified { inner, .. } => {
                let mut base = inner;
                for _ in 0..MAX_DEPTH {
                    match self.it.node(self.resolve(base)) {
                        Node::Qualified { inner, .. } => base = inner,
                        _ => break,
                    }
                }
                self.right(base)
            }
            Node::Vendor { inner, .. } => self.right(inner),
            Node::Pointer(pointee) => {
                if self.has_array(pointee) || self.has_function(pointee) {
                    self.push(")")?;
                }
                self.right(pointee)
            }
            Node::LRef(_) | Node::RRef(_) => {
                let (_, target) = self.collapse(id);
                if self.has_array(target) || self.has_function(target) {
                    self.push(")")?;
                }
                self.right(target)
            }
            Node::FunctionType { ret, params, cv, ref_q, noexcept } => {
                self.function_params(params)?;
                self.right(ret)?;
                self.quals(cv)?;
                self.ref_qual(ref_q)?;
                if noexcept {
                    self.push(" noexcept")?;
                }
                Ok(())
            }
            Node::Array { elem, dim } => {
                if !self.out.ends_with(']') {
                    self.push(" ")?;
                }
                self.push("[")?;
                if dim != NONE {
                    self.print(dim)?;
                }
                self.push("]")?;
                self.right(elem)
            }
            Node::PtrMem { member, .. } => {
                if self.has_array(member) || self.has_function(member) {
                    self.push(")")?;
                }
                self.right(member)
            }
            Node::TParam { .. } if self.in_lambda => Ok(()),
            Node::TParam { .. } | Node::Forward { .. } => match self.param_value(id) {
                Some(target)
                    if !matches!(self.it.node(target), Node::TParam { .. } | Node::Forward { .. }) =>
                {
                    self.right(target)
                }
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }
}

// ---- identifiers, kinds, parameters -------------------------------------------------------

/// What the full form printed: its text and where it has each template's arguments.
#[derive(Default)]
struct Printed<'a> {
    full: &'a str,
    spans: &'a [(Id, u32, u32)],
}

impl Printed<'_> {
    fn args(&self, id: Id) -> Option<&str> {
        let &(_, start, end) = self.spans.iter().find(|s| s.0 == id)?;
        self.full.get(start as usize..end as usize)
    }
}

impl Itanium {
    /// Prints `id` in `mode` into `tmp` (cleared); `false` if it did not fit.
    fn text_of(&self, id: Id, mode: Mode, tmp: &mut String) -> bool {
        let mut p = Printer::new(self, tmp, mode);
        p.print(id).is_ok()
    }

    /// The C identifier of a name (`docs/internals/NAMES.md`, "Identifiers").
    fn ident(&self, id: Id, spell: &mut Ident<'_>, tmp: &mut String, printed: &Printed<'_>, depth: u32) {
        if depth > MAX_DEPTH {
            spell.word("x");
            return;
        }
        let depth = depth + 1;
        match self.node(id) {
            Node::Source(span) => {
                let text =
                    self.input.get(span.start as usize..(span.start + span.len) as usize).unwrap_or(&[]);
                spell.word(std::str::from_utf8(text).unwrap_or("x"));
            }
            Node::Text("(anonymous namespace)") => spell.word("anon"),
            Node::Text(text) => spell.sanitized(text),
            Node::Std(s) => {
                for part in s.short().split("::") {
                    spell.component();
                    spell.word(part);
                }
            }
            Node::Nested { prefix, name } => {
                self.ident(prefix, spell, tmp, printed, depth);
                spell.component();
                self.ident(name, spell, tmp, printed, depth);
            }
            Node::Template { name, args } => {
                self.ident(name, spell, tmp, printed, depth);
                // The arguments as the full form printed them, else printed now.
                match printed.args(id) {
                    Some(text) => spell.arguments(text, true),
                    None => {
                        tmp.clear();
                        let mut p = Printer::new(self, tmp, Mode::Full);
                        let ok = p.list(args, ", ").is_ok();
                        spell.arguments(tmp, ok);
                    }
                }
            }
            Node::AbiTag { name, .. } => self.ident(name, spell, tmp, printed, depth),
            Node::Ctor { class, variant } => {
                self.base_ident(class, spell, tmp, printed, depth);
                spell.raw(match variant {
                    b'2' => "_base",
                    b'3' => "_alloc",
                    b'4' => "_unified",
                    b'5' => "_comdat",
                    _ => "",
                });
            }
            Node::Dtor { variant, .. } => spell.raw(match variant {
                b'0' => "dtor_deleting",
                b'2' => "dtor_base",
                b'4' => "dtor_unified",
                b'5' => "dtor_comdat",
                _ => "dtor",
            }),
            Node::Operator(index) => {
                spell.raw("operator_");
                spell.raw(op_at(index).ident);
            }
            Node::Conversion(ty) => {
                spell.raw("operator_");
                let ok = self.text_of(ty, Mode::Full, tmp);
                spell.type_text(tmp, ok);
            }
            Node::LiteralOperator(span) => {
                spell.raw("operator_lit_");
                let text =
                    self.input.get(span.start as usize..(span.start + span.len) as usize).unwrap_or(&[]);
                spell.word(std::str::from_utf8(text).unwrap_or("x"));
            }
            Node::VendorOperator(span) => {
                spell.raw("operator_");
                let text =
                    self.input.get(span.start as usize..(span.start + span.len) as usize).unwrap_or(&[]);
                spell.word(std::str::from_utf8(text).unwrap_or("x"));
            }
            Node::Lambda { number, .. } => {
                spell.raw("lambda_");
                spell.number(number);
            }
            Node::Unnamed(number) => {
                spell.raw("unnamed_");
                spell.number(number);
            }
            Node::Binding(list) => {
                spell.raw("binding");
                for &item in self.items(list) {
                    spell.raw("_");
                    self.ident(item, spell, tmp, printed, depth);
                }
            }
            Node::Local { encoding, entity } => {
                self.ident(encoding, spell, tmp, printed, depth);
                spell.component();
                self.ident(entity, spell, tmp, printed, depth);
            }
            Node::DefaultArg { number, entity } => {
                spell.raw("default_arg_");
                spell.number(number);
                spell.component();
                self.ident(entity, spell, tmp, printed, depth);
            }
            Node::StringLiteral => spell.raw("string_literal"),
            Node::Function { name, .. } => self.ident(name, spell, tmp, printed, depth),
            Node::Special { what, a, b } => {
                if what == Special::ConstructionVtable {
                    self.ident_type(a, spell, tmp, printed, depth);
                    spell.raw("_in_");
                    self.ident_type(b, spell, tmp, printed, depth);
                } else if what.of_encoding() {
                    self.ident(a, spell, tmp, printed, depth);
                } else {
                    self.ident_type(a, spell, tmp, printed, depth);
                }
                spell.component();
                spell.raw(what.ident());
                if let Special::RefTemp(n) = what {
                    spell.raw("_");
                    spell.number(n);
                }
            }
            Node::CloneSuffix { inner, suffix } => {
                self.ident(inner, spell, tmp, printed, depth);
                let text = self
                    .input
                    .get(suffix.start as usize..(suffix.start + suffix.len) as usize)
                    .unwrap_or(&[]);
                spell.raw("_");
                spell.sanitized(std::str::from_utf8(text).unwrap_or("x"));
            }
            Node::TParam { parsed, .. } | Node::Forward { target: parsed, .. } if parsed != NONE => {
                self.ident(parsed, spell, tmp, printed, depth)
            }
            _ => self.ident_type(id, spell, tmp, printed, depth),
        }
    }

    /// A type as part of an identifier: a name spells as a name, anything else as its text.
    fn ident_type(&self, id: Id, spell: &mut Ident<'_>, tmp: &mut String, printed: &Printed<'_>, depth: u32) {
        match self.node(id) {
            Node::Source(_)
            | Node::Nested { .. }
            | Node::Template { .. }
            | Node::Std(_)
            | Node::AbiTag { .. }
            | Node::Local { .. } => self.ident(id, spell, tmp, printed, depth),
            Node::Text("(anonymous namespace)") => spell.word("anon"),
            _ => {
                let ok = self.text_of(id, Mode::Full, tmp);
                spell.type_text(tmp, ok);
            }
        }
    }

    fn base_ident(&self, id: Id, spell: &mut Ident<'_>, tmp: &mut String, printed: &Printed<'_>, depth: u32) {
        match self.node(id) {
            Node::Nested { name, .. } | Node::Template { name, .. } | Node::AbiTag { name, .. } => {
                self.base_ident(name, spell, tmp, printed, depth + 1)
            }
            Node::Std(s) => spell.word(s.base()),
            Node::TParam { parsed: target, .. } | Node::Forward { target, .. } if target != NONE => {
                self.base_ident(target, spell, tmp, printed, depth + 1)
            }
            _ => self.ident(id, spell, tmp, printed, depth + 1),
        }
    }

    /// What the name is.
    fn kind(&self, root: Id) -> Kind {
        let mut kind = Kind::empty();
        let mut id = root;
        for _ in 0..MAX_DEPTH {
            match self.node(id) {
                Node::CloneSuffix { inner, .. } => {
                    kind |= Kind::CLONE;
                    id = inner;
                }
                Node::Special { what, a, .. } => {
                    kind |= what.kind();
                    if !what.of_encoding() {
                        return kind;
                    }
                    id = a;
                }
                Node::Function { name, .. } => {
                    kind |= Kind::FUNCTION;
                    return kind | self.name_kind(name);
                }
                _ => return kind | self.name_kind(id),
            }
        }
        kind
    }

    /// The kind of the last component of a name.
    fn name_kind(&self, mut id: Id) -> Kind {
        let mut kind = Kind::empty();
        for _ in 0..MAX_DEPTH {
            match self.node(id) {
                Node::Nested { name, .. } | Node::AbiTag { name, .. } => id = name,
                Node::Template { name, .. } => {
                    kind |= Kind::TEMPLATE;
                    id = name;
                }
                Node::Local { entity, .. } => {
                    kind |= Kind::LOCAL;
                    id = entity;
                }
                Node::DefaultArg { entity, .. } => id = entity,
                Node::Ctor { .. } => return kind | Kind::CTOR,
                Node::Dtor { .. } => return kind | Kind::DTOR,
                Node::Operator(_) | Node::LiteralOperator(_) | Node::VendorOperator(_) => {
                    return kind | Kind::OPERATOR;
                }
                Node::Conversion(_) => return kind | Kind::OPERATOR | Kind::CONVERSION,
                Node::Lambda { .. } => return kind | Kind::LAMBDA,
                _ => return kind,
            }
        }
        kind
    }

    /// The name of a `Function` node.
    fn function_name(&self, function: Id) -> Id {
        match self.node(function) {
            Node::Function { name, .. } => name,
            _ => NONE,
        }
    }

    /// Whether name `id` prints the same in the short form as in the full one.
    fn same_in_short(&self, id: Id, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        match self.node(id) {
            Node::Source(_) | Node::Text(_) | Node::Operator(_) | Node::Unnamed(_) => true,
            Node::Nested { prefix, name } => {
                self.same_in_short(prefix, depth + 1) && self.same_in_short(name, depth + 1)
            }
            Node::Ctor { class, .. } | Node::Dtor { class, .. } => self.same_in_short(class, depth + 1),
            _ => false,
        }
    }

    /// The function a name is the encoding of (through clone suffixes and thunks), or `NONE`.
    fn function_of(&self, root: Id) -> Id {
        let mut id = root;
        for _ in 0..MAX_DEPTH {
            match self.node(id) {
                Node::CloneSuffix { inner, .. } => id = inner,
                Node::Special { what, a, .. } if what.of_encoding() => id = a,
                Node::Function { .. } => return id,
                _ => return NONE,
            }
        }
        NONE
    }
}
