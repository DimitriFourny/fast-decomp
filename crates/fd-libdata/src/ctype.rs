//! A small C type model: interned type nodes in a [`TypeTable`], referenced by [`TypeId`].
//!
//! The model keeps what a prototype needs to be printed as C and what analysis needs to place
//! values: integers by kind (width and signedness come from the [`Abi`]), floats, pointers with a
//! `const` pointee, arrays, function pointers, struct / union / enum references by name, and
//! typedef names over any of them. Record layouts are not part of a type: they are looked up by
//! name (see `Library::record`).

use std::borrow::Cow;
use std::fmt;

use crate::abi::{Abi, FloatKind, IntKind, Layout};
use crate::hash::FxMap;

/// Index of a type in its [`TypeTable`]. Equal ids mean structurally equal types.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TypeId(u32);

/// Index of an interned name in a [`TypeTable`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Symbol(u32);

/// Index of a function signature in a [`TypeTable`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SigId(u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Type {
    Void,
    Bool,
    Int(IntKind),
    Float(FloatKind),
    /// `va_list` as a parameter: one pointer-sized value on the three ABIs.
    VaList,
    Pointer {
        to: TypeId,
        const_pointee: bool,
    },
    /// `count` is `None` for an array of unknown extent (`char name[]`).
    Array {
        of: TypeId,
        count: Option<u32>,
    },
    /// Pointer to function. `None`: a code pointer whose signature the data does not record.
    FnPtr(Option<SigId>),
    /// A struct or union named as in C (`struct stat`, `union sigval`), or the typedef name of a
    /// record that has no tag (`div_t`). The layout, when known, is found by this name.
    Record(Symbol),
    /// An enum by tag (empty for an unnamed enum) with its underlying integer type.
    Enum {
        name: Symbol,
        underlying: IntKind,
    },
    Typedef {
        name: Symbol,
        to: TypeId,
    },
}

/// A function type behind a [`Type::FnPtr`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Sig {
    pub ret: TypeId,
    params: (u32, u32),
    pub variadic: bool,
    /// False for a K&R declaration `T (*)()`: the parameter list is unspecified, not empty.
    pub prototyped: bool,
}

/// What a value of a type is to the machine, typedefs and enums resolved.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scalar {
    Int { bits: u32, signed: bool },
    Float { bits: u32 },
    Pointer,
}

type SigKey = (TypeId, bool, bool, Box<[TypeId]>);

/// Interned types, names and signatures of one ABI. Insert-only; ids are assigned in insertion
/// order, so a table built from the same input in the same order is identical.
pub struct TypeTable {
    abi: Abi,
    types: Vec<Type>,
    type_ids: FxMap<Type, TypeId>,
    names: Vec<Cow<'static, str>>,
    name_ids: FxMap<Cow<'static, str>, Symbol>,
    sigs: Vec<Sig>,
    sig_params: Vec<TypeId>,
    sig_ids: FxMap<SigKey, SigId>,
}

impl TypeTable {
    pub fn new(abi: Abi) -> Self {
        TypeTable {
            abi,
            types: Vec::new(),
            type_ids: FxMap::default(),
            names: Vec::new(),
            name_ids: FxMap::default(),
            sigs: Vec::new(),
            sig_params: Vec::new(),
            sig_ids: FxMap::default(),
        }
    }

    pub fn abi(&self) -> Abi {
        self.abi
    }

    pub fn len(&self) -> usize {
        self.types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    pub fn intern(&mut self, ty: Type) -> TypeId {
        if let Some(&id) = self.type_ids.get(&ty) {
            return id;
        }
        let id = TypeId(self.types.len() as u32);
        self.types.push(ty);
        self.type_ids.insert(ty, id);
        id
    }

    /// The type behind `id`. An id from another table yields `Void` rather than a panic.
    pub fn get(&self, id: TypeId) -> Type {
        self.types.get(id.0 as usize).copied().unwrap_or(Type::Void)
    }

    pub fn pointer_to(&mut self, to: TypeId, const_pointee: bool) -> TypeId {
        self.intern(Type::Pointer { to, const_pointee })
    }

    /// Interns a name that lives as long as the program (the embedded data): no copy.
    pub fn symbol_static(&mut self, name: &'static str) -> Symbol {
        self.symbol_cow(Cow::Borrowed(name))
    }

    /// Interns a name, copying it when new.
    pub fn symbol(&mut self, name: &str) -> Symbol {
        match self.name_ids.get(name) {
            Some(&symbol) => symbol,
            None => self.symbol_cow(Cow::Owned(name.to_owned())),
        }
    }

    fn symbol_cow(&mut self, name: Cow<'static, str>) -> Symbol {
        if let Some(&symbol) = self.name_ids.get(name.as_ref()) {
            return symbol;
        }
        let symbol = Symbol(self.names.len() as u32);
        self.names.push(name.clone());
        self.name_ids.insert(name, symbol);
        symbol
    }

    pub fn name(&self, symbol: Symbol) -> &str {
        self.names.get(symbol.0 as usize).map_or("", |name| name.as_ref())
    }

    pub fn intern_sig(&mut self, ret: TypeId, params: &[TypeId], variadic: bool, prototyped: bool) -> SigId {
        let key: SigKey = (ret, variadic, prototyped, params.into());
        if let Some(&id) = self.sig_ids.get(&key) {
            return id;
        }
        let start = self.sig_params.len() as u32;
        self.sig_params.extend_from_slice(params);
        let id = SigId(self.sigs.len() as u32);
        self.sigs.push(Sig { ret, params: (start, params.len() as u32), variadic, prototyped });
        self.sig_ids.insert(key, id);
        id
    }

    pub fn sig(&self, id: SigId) -> Option<&Sig> {
        self.sigs.get(id.0 as usize)
    }

    pub fn sig_params(&self, sig: &Sig) -> &[TypeId] {
        let (start, len) = sig.params;
        self.sig_params.get(start as usize..(start + len) as usize).unwrap_or(&[])
    }

    /// `id` with typedef names removed (the first non-typedef type behind it).
    pub fn strip_typedefs(&self, mut id: TypeId) -> TypeId {
        // Typedefs are interned after their target, so the chain is finite; the bound only guards
        // against a table corrupted by hand.
        for _ in 0..64 {
            match self.get(id) {
                Type::Typedef { to, .. } => id = to,
                _ => break,
            }
        }
        id
    }

    /// How a value of the type is held in a register, or `None` for `void`, arrays and records.
    pub fn scalar(&self, id: TypeId) -> Option<Scalar> {
        match self.get(self.strip_typedefs(id)) {
            Type::Bool => Some(Scalar::Int { bits: 8, signed: false }),
            Type::Int(kind) | Type::Enum { underlying: kind, .. } => {
                let layout = self.abi.int(kind);
                Some(Scalar::Int { bits: layout.bits, signed: layout.signed })
            }
            Type::Float(kind) => Some(Scalar::Float { bits: self.abi.float_bits(kind) }),
            Type::Pointer { .. } | Type::FnPtr(_) | Type::VaList => Some(Scalar::Pointer),
            Type::Void | Type::Array { .. } | Type::Record(_) | Type::Typedef { .. } => None,
        }
    }

    /// Size and alignment of the type. `record` supplies the layout of a record by name; `None`
    /// when a record or an array extent is unknown, and for `void`.
    pub fn layout(&self, id: TypeId, record: &dyn Fn(&str) -> Option<Layout>) -> Option<Layout> {
        match self.get(self.strip_typedefs(id)) {
            Type::Void | Type::Typedef { .. } => None,
            Type::Bool => Some(Layout::scalar(1)),
            Type::Int(kind) | Type::Enum { underlying: kind, .. } => {
                Some(Layout::scalar(self.abi.int(kind).bits / 8))
            }
            Type::Float(kind) => Some(self.abi.float(kind)),
            Type::Pointer { .. } | Type::FnPtr(_) | Type::VaList => Some(Abi::POINTER),
            Type::Array { of, count } => {
                let element = self.layout(of, record)?;
                Some(Layout { size: element.size.checked_mul(u64::from(count?))?, align: element.align })
            }
            Type::Record(name) => record(self.name(name)),
        }
    }

    /// The type as an abstract C declarator: `const char *`, `int (*)(void *, size_t)`, `DWORD`.
    pub fn display(&self, id: TypeId) -> TypeDisplay<'_> {
        TypeDisplay { types: self, id, name: "" }
    }

    /// A C declaration of `name` with the type: `char buf[16]`, `void (*handler)(int)`.
    pub fn display_named<'a>(&'a self, id: TypeId, name: &'a str) -> TypeDisplay<'a> {
        TypeDisplay { types: self, id, name }
    }

    /// Writes the declaration of `declarator` with type `id` (C declarators read inside out, so
    /// the text accumulated so far is wrapped by each pointer, array and function level).
    fn declare(&self, id: TypeId, is_const: bool, declarator: String, depth: u32) -> String {
        let join = |base: &str| {
            let qualifier = if is_const { "const " } else { "" };
            if declarator.is_empty() {
                format!("{qualifier}{base}")
            } else {
                format!("{qualifier}{base} {declarator}")
            }
        };
        if depth > 32 {
            return join("?");
        }
        match self.get(id) {
            Type::Void => join("void"),
            Type::Bool => join("bool"),
            Type::Int(kind) => join(kind.spelling()),
            Type::Float(kind) => join(kind.spelling()),
            Type::VaList => join("va_list"),
            Type::Record(name) | Type::Typedef { name, .. } => join(self.name(name)),
            Type::Enum { name, .. } => match self.name(name) {
                "" => join("enum"),
                tag => join(&format!("enum {tag}")),
            },
            // No C spelling says "pointer to some function"; this one is ours.
            Type::FnPtr(None) => join("fnptr_t"),
            Type::Pointer { to, const_pointee } => {
                let qualifier = if is_const { "const " } else { "" };
                let mut inner = format!("*{qualifier}{declarator}");
                if matches!(self.get(to), Type::Array { .. }) {
                    inner = format!("({inner})");
                }
                self.declare(to, const_pointee, inner.trim_end().to_owned(), depth + 1)
            }
            Type::Array { of, count } => {
                let extent = count.map(|count| count.to_string()).unwrap_or_default();
                self.declare(of, is_const, format!("{declarator}[{extent}]"), depth + 1)
            }
            Type::FnPtr(Some(sig)) => {
                let Some(sig) = self.sig(sig) else { return join("?") };
                let qualifier = if is_const { "const " } else { "" };
                let mut params: Vec<String> = self
                    .sig_params(sig)
                    .iter()
                    .map(|&param| self.declare(param, false, String::new(), depth + 1))
                    .collect();
                if sig.variadic {
                    params.push("...".to_owned());
                } else if params.is_empty() && sig.prototyped {
                    params.push("void".to_owned());
                }
                let inner = format!("(*{qualifier}{declarator})({})", params.join(", "));
                self.declare(sig.ret, false, inner, depth + 1)
            }
        }
    }
}

/// Formats a type as C; see [`TypeTable::display`]. Allocates: meant for output, not analysis.
pub struct TypeDisplay<'a> {
    types: &'a TypeTable,
    id: TypeId,
    name: &'a str,
}

impl fmt::Display for TypeDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.types.declare(self.id, false, self.name.to_owned(), 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TypeTable {
        TypeTable::new(Abi::Win64)
    }

    #[test]
    fn interning_is_structural() {
        let mut types = table();
        let int = types.intern(Type::Int(IntKind::Int));
        let a = types.pointer_to(int, true);
        let b = types.pointer_to(int, true);
        let c = types.pointer_to(int, false);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(types.len(), 3);
        assert_eq!(types.symbol("HWND"), types.symbol_static("HWND"));
    }

    #[test]
    fn declarators_print_as_c() {
        let mut types = table();
        let void = types.intern(Type::Void);
        let chr = types.intern(Type::Int(IntKind::Char));
        let int = types.intern(Type::Int(IntKind::Int));
        let size = types.intern(Type::Int(IntKind::SizeT));
        let cstr = types.pointer_to(chr, true);
        assert_eq!(types.display(cstr).to_string(), "const char *");
        assert_eq!(types.display_named(cstr, "s").to_string(), "const char *s");
        let argv = types.pointer_to(cstr, false);
        assert_eq!(types.display_named(argv, "argv").to_string(), "const char **argv");
        let char_ptr = types.pointer_to(chr, false);
        let const_ptr = types.pointer_to(char_ptr, true);
        assert_eq!(types.display_named(const_ptr, "p").to_string(), "char *const *p");

        let buf = types.intern(Type::Array { of: chr, count: Some(16) });
        assert_eq!(types.display_named(buf, "buf").to_string(), "char buf[16]");
        let pbuf = types.pointer_to(buf, false);
        assert_eq!(types.display_named(pbuf, "p").to_string(), "char (*p)[16]");
        let open = types.intern(Type::Array { of: int, count: None });
        assert_eq!(types.display(open).to_string(), "int []");

        let void_ptr = types.pointer_to(void, false);
        let sig = types.intern_sig(int, &[void_ptr, size], false, true);
        let callback = types.intern(Type::FnPtr(Some(sig)));
        assert_eq!(types.display(callback).to_string(), "int (*)(void *, size_t)");
        assert_eq!(types.display_named(callback, "cmp").to_string(), "int (*cmp)(void *, size_t)");
        let none = types.intern_sig(void, &[], false, true);
        let unknown = types.intern_sig(void, &[], false, false);
        let variadic = types.intern_sig(int, &[cstr], true, true);
        let none = types.intern(Type::FnPtr(Some(none)));
        let unknown = types.intern(Type::FnPtr(Some(unknown)));
        let variadic = types.intern(Type::FnPtr(Some(variadic)));
        assert_eq!(types.display(none).to_string(), "void (*)(void)");
        assert_eq!(types.display(unknown).to_string(), "void (*)()");
        assert_eq!(types.display(variadic).to_string(), "int (*)(const char *, ...)");
        // A function returning a function pointer nests the declarator.
        let returns_callback = types.intern_sig(callback, &[int], false, true);
        let nested = types.intern(Type::FnPtr(Some(returns_callback)));
        assert_eq!(types.display_named(nested, "f").to_string(), "int (*(*f)(int))(void *, size_t)");

        let stat = types.symbol("struct stat");
        let stat = types.intern(Type::Record(stat));
        let stat_ptr = types.pointer_to(stat, false);
        assert_eq!(types.display_named(stat_ptr, "st").to_string(), "struct stat *st");
        let dword = types.symbol("DWORD");
        let ulong = types.intern(Type::Int(IntKind::ULong));
        let dword = types.intern(Type::Typedef { name: dword, to: ulong });
        assert_eq!(types.display(dword).to_string(), "DWORD");
        let tag = types.symbol("_FINDEX_INFO_LEVELS");
        let level = types.intern(Type::Enum { name: tag, underlying: IntKind::UInt });
        assert_eq!(types.display(level).to_string(), "enum _FINDEX_INFO_LEVELS");
        let opaque = types.intern(Type::FnPtr(None));
        assert_eq!(types.display_named(opaque, "f").to_string(), "fnptr_t f");
    }

    #[test]
    fn scalars_and_layouts_follow_the_abi() {
        for (abi, long_bytes) in [(Abi::Win64, 4), (Abi::SysV, 8), (Abi::DarwinArm64, 8)] {
            let mut types = TypeTable::new(abi);
            let ulong = types.intern(Type::Int(IntKind::ULong));
            let name = types.symbol("DWORD");
            let dword = types.intern(Type::Typedef { name, to: ulong });
            assert_eq!(types.scalar(dword), Some(Scalar::Int { bits: long_bytes * 8, signed: false }));
            let none = |_: &str| None;
            assert_eq!(types.layout(dword, &none), Some(Layout::scalar(long_bytes)));
            let array = types.intern(Type::Array { of: dword, count: Some(3) });
            assert_eq!(
                types.layout(array, &none),
                Some(Layout { size: u64::from(long_bytes) * 3, align: long_bytes })
            );
            assert_eq!(types.scalar(array), None);
            let pointer = types.pointer_to(array, false);
            assert_eq!(types.scalar(pointer), Some(Scalar::Pointer));
            assert_eq!(types.layout(pointer, &none), Some(Abi::POINTER));
            let point = types.symbol("struct tagPOINT");
            let point = types.intern(Type::Record(point));
            assert_eq!(types.layout(point, &none), None);
            let known = |name: &str| (name == "struct tagPOINT").then_some(Layout { size: 8, align: 4 });
            assert_eq!(types.layout(point, &known), Some(Layout { size: 8, align: 4 }));
            let open = types.intern(Type::Array { of: point, count: None });
            assert_eq!(types.layout(open, &known), None);
            let void = types.intern(Type::Void);
            assert_eq!(types.layout(void, &none), None);
            let tag = types.symbol("E");
            let e = types.intern(Type::Enum { name: tag, underlying: IntKind::Int });
            assert_eq!(types.scalar(e), Some(Scalar::Int { bits: 32, signed: true }));
            let ld = types.intern(Type::Float(FloatKind::LongDouble));
            let bits = if abi == Abi::SysV { 80 } else { 64 };
            assert_eq!(types.scalar(ld), Some(Scalar::Float { bits }));
        }
    }

    #[test]
    fn foreign_ids_do_not_panic() {
        let types = table();
        assert_eq!(types.get(TypeId(7)), Type::Void);
        assert_eq!(types.name(Symbol(3)), "");
        assert!(types.sig(SigId(1)).is_none());
    }
}
