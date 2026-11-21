//! The three C ABIs the library data describes, and the scalar layouts that differ between them.

/// A C data model plus calling convention. `Win64` is the Microsoft x64 ABI (LLP64), `SysV` the
/// System V AMD64 ABI as glibc uses it (LP64), `DarwinArm64` Apple's arm64 ABI (LP64).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Abi {
    Win64,
    SysV,
    DarwinArm64,
}

/// C integer types. The kind keeps the source spelling; [`Abi::int`] gives width and signedness.
/// `Int64` / `UInt64` are exactly 64 bits on every ABI (`int64_t`), unlike `Long` and `LongLong`
/// whose spelling matters when a prototype is printed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum IntKind {
    Char,
    SChar,
    UChar,
    Short,
    UShort,
    Int,
    UInt,
    Long,
    ULong,
    LongLong,
    ULongLong,
    Int64,
    UInt64,
    WChar,
    SizeT,
    SSizeT,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FloatKind {
    Float,
    Double,
    LongDouble,
}

/// Width and signedness of an integer type on one ABI.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IntLayout {
    pub bits: u32,
    pub signed: bool,
}

/// Size and alignment in bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    pub size: u64,
    pub align: u32,
}

impl Layout {
    pub(crate) const fn scalar(bytes: u32) -> Layout {
        Layout { size: bytes as u64, align: bytes }
    }
}

impl Abi {
    pub const ALL: [Abi; 3] = [Abi::Win64, Abi::SysV, Abi::DarwinArm64];

    /// Pointers are 64 bits on the three ABIs.
    pub const POINTER: Layout = Layout::scalar(8);

    /// The name used in the data files (`!family`, `!records` and `!constants` directives).
    pub fn name(self) -> &'static str {
        match self {
            Abi::Win64 => "win64",
            Abi::SysV => "sysv-amd64",
            Abi::DarwinArm64 => "darwin-arm64",
        }
    }

    pub fn from_name(name: &str) -> Option<Abi> {
        Abi::ALL.into_iter().find(|abi| abi.name() == name)
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }

    /// Width and signedness of `kind`. `long` is 32 bits on Win64; `wchar_t` is an unsigned 16-bit
    /// type there and a signed 32-bit one elsewhere; plain `char` is signed on all three.
    pub fn int(self, kind: IntKind) -> IntLayout {
        let long = if self == Abi::Win64 { 32 } else { 64 };
        let (bits, signed) = match kind {
            IntKind::Char | IntKind::SChar => (8, true),
            IntKind::UChar => (8, false),
            IntKind::Short => (16, true),
            IntKind::UShort => (16, false),
            IntKind::Int => (32, true),
            IntKind::UInt => (32, false),
            IntKind::Long => (long, true),
            IntKind::ULong => (long, false),
            IntKind::LongLong | IntKind::Int64 | IntKind::SSizeT => (64, true),
            IntKind::ULongLong | IntKind::UInt64 | IntKind::SizeT => (64, false),
            IntKind::WChar if self == Abi::Win64 => (16, false),
            IntKind::WChar => (32, true),
        };
        IntLayout { bits, signed }
    }

    /// Storage of a floating type. `long double` is the x87 80-bit format in 16 bytes on SysV and
    /// a plain `double` for the Microsoft and Apple arm64 runtimes (a mingw-compiled caller uses
    /// the x87 format internally, but the system DLLs it imports from do not).
    pub fn float(self, kind: FloatKind) -> Layout {
        match kind {
            FloatKind::Float => Layout::scalar(4),
            FloatKind::Double => Layout::scalar(8),
            FloatKind::LongDouble if self == Abi::SysV => Layout::scalar(16),
            FloatKind::LongDouble => Layout::scalar(8),
        }
    }

    /// Significant bits of a floating type: 32, 64 or 80.
    pub fn float_bits(self, kind: FloatKind) -> u32 {
        match kind {
            FloatKind::Float => 32,
            FloatKind::Double => 64,
            FloatKind::LongDouble if self == Abi::SysV => 80,
            FloatKind::LongDouble => 64,
        }
    }
}

impl IntKind {
    /// The C spelling.
    pub fn spelling(self) -> &'static str {
        match self {
            IntKind::Char => "char",
            IntKind::SChar => "signed char",
            IntKind::UChar => "unsigned char",
            IntKind::Short => "short",
            IntKind::UShort => "unsigned short",
            IntKind::Int => "int",
            IntKind::UInt => "unsigned int",
            IntKind::Long => "long",
            IntKind::ULong => "unsigned long",
            IntKind::LongLong => "long long",
            IntKind::ULongLong => "unsigned long long",
            IntKind::Int64 => "int64_t",
            IntKind::UInt64 => "uint64_t",
            IntKind::WChar => "wchar_t",
            IntKind::SizeT => "size_t",
            IntKind::SSizeT => "ssize_t",
        }
    }
}

impl FloatKind {
    pub fn spelling(self) -> &'static str {
        match self {
            FloatKind::Float => "float",
            FloatKind::Double => "double",
            FloatKind::LongDouble => "long double",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_and_wchar_follow_the_data_model() {
        assert_eq!(Abi::Win64.int(IntKind::Long), IntLayout { bits: 32, signed: true });
        assert_eq!(Abi::SysV.int(IntKind::ULong), IntLayout { bits: 64, signed: false });
        assert_eq!(Abi::DarwinArm64.int(IntKind::Long).bits, 64);
        assert_eq!(Abi::Win64.int(IntKind::WChar), IntLayout { bits: 16, signed: false });
        assert_eq!(Abi::SysV.int(IntKind::WChar), IntLayout { bits: 32, signed: true });
        for abi in Abi::ALL {
            assert_eq!(abi.int(IntKind::SizeT), IntLayout { bits: 64, signed: false });
            assert_eq!(abi.int(IntKind::LongLong).bits, 64);
            assert_eq!(Abi::from_name(abi.name()), Some(abi));
        }
    }

    #[test]
    fn long_double_is_extended_only_on_sysv() {
        assert_eq!(Abi::SysV.float(FloatKind::LongDouble), Layout { size: 16, align: 16 });
        assert_eq!(Abi::SysV.float_bits(FloatKind::LongDouble), 80);
        assert_eq!(Abi::Win64.float(FloatKind::LongDouble), Layout { size: 8, align: 8 });
        assert_eq!(Abi::DarwinArm64.float_bits(FloatKind::LongDouble), 64);
    }
}
