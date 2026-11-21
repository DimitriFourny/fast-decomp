//! Named opaque operations of x86-64: instructions whose exact semantics would be large and rare
//! (or are not a function of the modelled state). Operands and results are explicit values.

use fd_ir::{IntrinsicDesc, Ty};

macro_rules! intrinsics {
    ($($index:literal $konst:ident $name:literal ($($param:ident),*) -> ($($result:ident),*) $pure:literal;)*) => {
        $(pub const $konst: u32 = $index;)*
        pub static INTRINSICS: &[IntrinsicDesc] = &[$(IntrinsicDesc {
            name: $name,
            params: &[$(Ty::$param),*],
            results: &[$(Ty::$result),*],
            pure: $pure,
        }),*];
    };
}

intrinsics! {
    // (eax, ecx) -> (eax, ebx, ecx, edx)
    0 CPUID "cpuid" (I32, I32) -> (I32, I32, I32, I32) false;
    // () -> (eax, edx)
    1 RDTSC "rdtsc" () -> (I32, I32) false;
    // () -> (eax, edx, ecx)
    2 RDTSCP "rdtscp" () -> (I32, I32, I32) false;
    // (ecx) -> (eax, edx)
    3 XGETBV "xgetbv" (I32) -> (I32, I32) false;
    // () -> (random bits, success); narrower forms truncate the bits.
    4 RDRAND "rdrand" () -> (I64, I1) false;
    5 RDSEED "rdseed" () -> (I64, I1) false;
    6 PAUSE "pause" () -> () false;
    7 LFENCE "lfence" () -> () false;
    8 MFENCE "mfence" () -> () false;
    9 SFENCE "sfence" () -> () false;
    // (source, mask) -> result; the 32-bit forms zero-extend their operands.
    10 PDEP "pdep" (I64, I64) -> (I64) true;
    11 PEXT "pext" (I64, I64) -> (I64) true;
    // (bytes, control) -> shuffled bytes
    12 PSHUFB "pshufb" (I128, I128) -> (I128) true;
    // (state, round key) -> state
    13 AESENC "aesenc" (I128, I128) -> (I128) true;
    14 AESENCLAST "aesenclast" (I128, I128) -> (I128) true;
    15 AESDEC "aesdec" (I128, I128) -> (I128) true;
    16 AESDECLAST "aesdeclast" (I128, I128) -> (I128) true;
    17 AESIMC "aesimc" (I128) -> (I128) true;
    18 AESKEYGENASSIST "aeskeygenassist" (I128, I8) -> (I128) true;
    // (a, b, selector) -> carry-less product
    19 PCLMULQDQ "pclmulqdq" (I128, I128, I8) -> (I128) true;
    // (crc, data) -> crc, CRC-32C
    20 CRC32_8 "crc32_8" (I32, I8) -> (I32) true;
    21 CRC32_16 "crc32_16" (I32, I16) -> (I32) true;
    22 CRC32_32 "crc32_32" (I32, I32) -> (I32) true;
    23 CRC32_64 "crc32_64" (I32, I64) -> (I32) true;
    // Approximate reciprocal and reciprocal square root: results differ between processors.
    24 RCPSS "rcpss" (I32) -> (I32) true;
    25 RSQRTSS "rsqrtss" (I32) -> (I32) true;
    26 RCPPS "rcpps" (I128) -> (I128) true;
    27 RSQRTPS "rsqrtps" (I128) -> (I128) true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_index_the_table() {
        let isa = &crate::ISA;
        assert_eq!(isa.intrinsic_by_name("cpuid"), Some(CPUID));
        assert_eq!(isa.intrinsic_by_name("pshufb"), Some(PSHUFB));
        assert_eq!(isa.intrinsic_by_name("crc32_64"), Some(CRC32_64));
        assert_eq!(isa.intrinsic_by_name("rsqrtps"), Some(RSQRTPS));
        assert_eq!(INTRINSICS.len(), RSQRTPS as usize + 1);
        assert!(INTRINSICS[PDEP as usize].pure && !INTRINSICS[RDTSC as usize].pure);
    }
}
