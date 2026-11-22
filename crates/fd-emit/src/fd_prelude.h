/* fd_prelude.h: the types and helpers of fast-decomp's C-like output (docs/EMIT.md).
 *
 * The dialect is C as gcc compiles it for x86-64 with -fwrapv -fno-strict-aliasing: arithmetic
 * on a printed type is modular, a conversion to a signed type keeps the low bits, `>>` of a
 * negative value is arithmetic. With this header, emitted functions that use only scalar
 * integer operations compile; the integer helpers are checked against the IR's semantics by
 * fd-emit's tests (compiled and run on random inputs). Float helpers follow the IR's
 * definitions but are not executed by those tests; lane-wise (`v_*`) and wider-than-128-bit
 * operations are named in the text but not defined here.
 *
 * Every helper is exact on all inputs: shift counts at or above the width, the most negative
 * value, zero operands of bit counts. Helpers named with a width (`rol32`) take and return
 * values of that width; the `_w` forms take values of a width C has no type for in a wider
 * container, with the width as last argument, and return the exact zero-extended result.
 */
#ifndef FD_PRELUDE_H
#define FD_PRELUDE_H

/* Only headers that declare no function: decompiled functions may be named like libc's. */
#include <stdbool.h>
#include <stdint.h>

typedef unsigned __int128 uint128_t;
typedef __int128 int128_t;
typedef uint128_t v128_t;
typedef struct { uint64_t limb[4]; } v256_t;
typedef struct { uint64_t limb[8]; } v512_t;
typedef uint64_t (*fn_t)();
typedef struct { uint128_t reg[16]; } __regs_t;

#define FD_INLINE static inline __attribute__((unused))

/* ---- literals and markers ---- */

FD_INLINE uint128_t u128(uint64_t high, uint64_t low) { return (uint128_t)high << 64 | low; }

/* What the machine does is not modelled here; the arguments are what it reads. */
void __fd_unknown(const char *what, ...);
#define __unknown(...) __fd_unknown(__VA_ARGS__)
_Noreturn void __indirect_jump(uint64_t target, ...);
_Noreturn void __fd_trap(const char *kind);
#define __trap(kind) __fd_trap(kind)
#define __unreachable() __builtin_unreachable()
#define __regs(...) ((__regs_t){ { __VA_ARGS__ } })
/* A tail call returns whatever the callee returns. When the callee's prototype in scope is
 * `void` (a library function), the value is unknown; these forms compile either way and
 * evaluate the call once: `__tailcall` in a function returning several registers,
 * `__tailcall_value(T, ..)` in one returning an integer of type `T`. */
#define __fd_is_void(call) __builtin_types_compatible_p(__typeof__(call), void)
#define __fd_value(call) __builtin_choose_expr(__fd_is_void(call), 0, (call))
#define __tailcall(call) \
    __builtin_choose_expr(__fd_is_void(call), ((call), (__regs_t){ { 0 } }), ((__regs_t){ { __fd_value(call) } }))
#define __tailcall_value(T, call) ((T)__builtin_choose_expr(__fd_is_void(call), ((call), 0), (call)))

/* What a call or unknown effect left in a register it clobbers (premise P1): a value nothing
 * meaningful depends on, named after the register. The x86-64 ones; another ISA declares its own. */
#define FD_CLOBBERED(T, R) extern const T __clobbered_##R;
#define FD_CLOBBERED_GPRS(X) X(uint64_t, rax) X(uint64_t, rcx) X(uint64_t, rdx) X(uint64_t, rbx) \
    X(uint64_t, rsp) X(uint64_t, rbp) X(uint64_t, rsi) X(uint64_t, rdi) X(uint64_t, r8) X(uint64_t, r9) \
    X(uint64_t, r10) X(uint64_t, r11) X(uint64_t, r12) X(uint64_t, r13) X(uint64_t, r14) X(uint64_t, r15) \
    X(bool, cf) X(bool, pf) X(bool, af) X(bool, zf) X(bool, sf) X(bool, of)
FD_CLOBBERED_GPRS(FD_CLOBBERED)
#define FD_CLOBBERED_XMM(X) X(uint128_t, xmm0) X(uint128_t, xmm1) X(uint128_t, xmm2) X(uint128_t, xmm3) \
    X(uint128_t, xmm4) X(uint128_t, xmm5) X(uint128_t, xmm6) X(uint128_t, xmm7) X(uint128_t, xmm8) \
    X(uint128_t, xmm9) X(uint128_t, xmm10) X(uint128_t, xmm11) X(uint128_t, xmm12) X(uint128_t, xmm13) \
    X(uint128_t, xmm14) X(uint128_t, xmm15)
FD_CLOBBERED_XMM(FD_CLOBBERED)

/* Some value: architecturally undefined or not modelled (an `undef` of the IR). */
uint8_t __undef8(void);
uint16_t __undef16(void);
uint32_t __undef32(void);
uint64_t __undef64(void);
uint128_t __undef128(void);

/* ---- reinterpretation ---- */

FD_INLINE float as_f32(uint32_t bits) { float f; __builtin_memcpy(&f, &bits, 4); return f; }
FD_INLINE double as_f64(uint64_t bits) { double f; __builtin_memcpy(&f, &bits, 8); return f; }
FD_INLINE uint32_t as_u32(float f) { uint32_t bits; __builtin_memcpy(&bits, &f, 4); return bits; }
FD_INLINE uint64_t as_u64(double f) { uint64_t bits; __builtin_memcpy(&bits, &f, 8); return bits; }

/* ---- widths without a C type ---- */

FD_INLINE uint128_t fd_mask(unsigned bits) { return bits >= 128 ? ~(uint128_t)0 : ((uint128_t)1 << bits) - 1; }
/* The low `bits` bits of `x` read as a signed number. */
FD_INLINE int128_t sext(uint128_t x, unsigned bits) {
    return (int128_t)(x << (128 - bits)) >> (128 - bits);
}
FD_INLINE void store_w(void *addr, uint128_t value, unsigned bytes) { __builtin_memcpy(addr, &value, bytes); }
FD_INLINE uint128_t insert128(uint128_t a, uint128_t b, unsigned lo, unsigned bits) {
    uint128_t m = fd_mask(bits) << lo;
    return (a & ~m) | ((b << lo) & m);
}

/* ---- per standard width ---- */

#define FD_INT(W, U, S)                                                                            \
    FD_INLINE U shl##W(U a, uint128_t n) { return n >= W ? 0 : (U)(a << n); }                    \
    FD_INLINE U lshr##W(U a, uint128_t n) { return n >= W ? 0 : (U)(a >> n); }                   \
    FD_INLINE U ashr##W(U a, uint128_t n) { return (U)((S)a >> (n >= W ? W - 1 : (unsigned)n)); } \
    FD_INLINE U rol##W(U a, uint128_t n) {                                                       \
        unsigned k = (unsigned)(n % W);                                                         \
        return k == 0 ? a : (U)(a << k | a >> (W - k));                                         \
    }                                                                                            \
    FD_INLINE U ror##W(U a, uint128_t n) {                                                       \
        unsigned k = (unsigned)(n % W);                                                         \
        return k == 0 ? a : (U)(a >> k | a << (W - k));                                         \
    }                                                                                            \
    FD_INLINE U umin##W(U a, U b) { return a < b ? a : b; }                                      \
    FD_INLINE U umax##W(U a, U b) { return a > b ? a : b; }                                      \
    FD_INLINE U smin##W(U a, U b) { return (S)a < (S)b ? a : b; }                                \
    FD_INLINE U smax##W(U a, U b) { return (S)a > (S)b ? a : b; }                                \
    FD_INLINE U addsat_u##W(U a, U b) { U s = (U)(a + b); return s < a ? (U)~(U)0 : s; }       \
    FD_INLINE U subsat_u##W(U a, U b) { return a > b ? (U)(a - b) : 0; }                         \
    FD_INLINE U addsat_s##W(U a, U b) {                                                          \
        U s = (U)(a + b);                                                                        \
        if ((S)((s ^ a) & (s ^ b)) < 0) return (S)a < 0 ? (U)1 << (W - 1) : ((U)1 << (W - 1)) - 1; \
        return s;                                                                                \
    }                                                                                            \
    FD_INLINE U subsat_s##W(U a, U b) {                                                          \
        U d = (U)(a - b);                                                                        \
        if ((S)((a ^ b) & (a ^ d)) < 0) return (S)a < 0 ? (U)1 << (W - 1) : ((U)1 << (W - 1)) - 1; \
        return d;                                                                                \
    }                                                                                            \
    FD_INLINE U popcnt##W(U a) {                                                                 \
        U n = 0;                                                                                 \
        for (; a; a &= (U)(a - 1)) n++;                                                          \
        return n;                                                                                \
    }                                                                                            \
    FD_INLINE U clz##W(U a) {                                                                    \
        U n = 0;                                                                                 \
        for (U bit = (U)1 << (W - 1); bit && !(a & bit); bit >>= 1) n++;                        \
        return n;                                                                                \
    }                                                                                            \
    FD_INLINE U ctz##W(U a) {                                                                    \
        U n = 0;                                                                                 \
        for (U bit = 1; bit && !(a & bit); bit = (U)(bit << 1)) n++;                            \
        return n;                                                                                \
    }                                                                                            \
    FD_INLINE U bswap##W(U a) {                                                                  \
        U r = 0;                                                                                 \
        for (int i = 0; i < W / 8; i++) r = (U)(r << 8 | ((U)(a >> (8 * i)) & 0xff));           \
        return r;                                                                                \
    }                                                                                            \
    FD_INLINE bool add_carry_u##W(U a, U b) { return (U)(a + b) < a; }                          \
    FD_INLINE bool adc_carry_u##W(U a, U b, bool c) {                                            \
        U s = (U)(a + b);                                                                        \
        return s < a || (U)(s + c) < s;                                                          \
    }                                                                                            \
    FD_INLINE bool sub_borrow_u##W(U a, U b) { return a < b; }                                   \
    FD_INLINE bool sbb_borrow_u##W(U a, U b, bool c) { return a < b || (U)(a - b) < (U)c; }     \
    FD_INLINE bool adc_overflow_s##W(U a, U b, bool c) {                                         \
        U s = (U)(a + b + c);                                                                    \
        return (S)((s ^ a) & (s ^ b)) < 0;                                                       \
    }                                                                                            \
    FD_INLINE bool add_overflow_s##W(U a, U b) { return adc_overflow_s##W(a, b, 0); }           \
    FD_INLINE bool sbb_overflow_s##W(U a, U b, bool c) {                                         \
        U d = (U)(a - b - c);                                                                    \
        return (S)((a ^ b) & (a ^ d)) < 0;                                                       \
    }                                                                                            \
    FD_INLINE bool sub_overflow_s##W(U a, U b) { return sbb_overflow_s##W(a, b, 0); }           \
    FD_INLINE U truncsat_u##W(uint128_t a) { return a > (U)~(U)0 ? (U)~(U)0 : (U)a; }          \
    FD_INLINE U truncsat_s##W(int128_t a) {                                                      \
        int128_t hi = (int128_t)fd_mask(W - 1), lo = -hi - 1;                                     \
        return (U)(a < lo ? lo : a > hi ? hi : a);                                               \
    }                                                                                            \
    FD_INLINE U truncsat_su##W(int128_t a) { return a < 0 ? 0 : (uint128_t)a > (U)~(U)0 ? (U)~(U)0 : (U)a; }

FD_INT(8, uint8_t, int8_t)
FD_INT(16, uint16_t, int16_t)
FD_INT(32, uint32_t, int32_t)
FD_INT(64, uint64_t, int64_t)

FD_INLINE uint8_t mulhi_u8(uint8_t a, uint8_t b) { return (uint8_t)((unsigned)a * b >> 8); }
FD_INLINE uint8_t mulhi_s8(uint8_t a, uint8_t b) { return (uint8_t)((int)(int8_t)a * (int8_t)b >> 8); }
FD_INLINE uint16_t mulhi_u16(uint16_t a, uint16_t b) { return (uint16_t)((uint32_t)a * b >> 16); }
FD_INLINE uint16_t mulhi_s16(uint16_t a, uint16_t b) { return (uint16_t)((int32_t)(int16_t)a * (int16_t)b >> 16); }
FD_INLINE uint32_t mulhi_u32(uint32_t a, uint32_t b) { return (uint32_t)((uint64_t)a * b >> 32); }
FD_INLINE uint32_t mulhi_s32(uint32_t a, uint32_t b) { return (uint32_t)((int64_t)(int32_t)a * (int32_t)b >> 32); }
FD_INLINE uint64_t mulhi_u64(uint64_t a, uint64_t b) { return (uint64_t)((uint128_t)a * b >> 64); }
FD_INLINE uint64_t mulhi_s64(uint64_t a, uint64_t b) { return (uint64_t)((int128_t)(int64_t)a * (int64_t)b >> 64); }

FD_INLINE bool parity8(uint128_t a) { return !(popcnt8((uint8_t)a) & 1); }

/* ---- the same in a container: `bits` < the container's width ---- */

FD_INLINE uint128_t shl_w(uint128_t a, uint128_t n, unsigned bits) { return n >= bits ? 0 : (a << n) & fd_mask(bits); }
FD_INLINE uint128_t lshr_w(uint128_t a, uint128_t n, unsigned bits) { return n >= bits ? 0 : (a & fd_mask(bits)) >> n; }
FD_INLINE uint128_t ashr_w(uint128_t a, uint128_t n, unsigned bits) {
    return (uint128_t)(sext(a, bits) >> (n >= bits ? bits - 1 : (unsigned)n)) & fd_mask(bits);
}
FD_INLINE uint128_t rol_w(uint128_t a, uint128_t n, unsigned bits) {
    unsigned k = (unsigned)(n % bits);
    a &= fd_mask(bits);
    return k == 0 ? a : ((a << k) | (a >> (bits - k))) & fd_mask(bits);
}
FD_INLINE uint128_t ror_w(uint128_t a, uint128_t n, unsigned bits) { return rol_w(a, bits - n % bits, bits); }
FD_INLINE uint128_t umin_w(uint128_t a, uint128_t b, unsigned bits) { a &= fd_mask(bits); b &= fd_mask(bits); return a < b ? a : b; }
FD_INLINE uint128_t umax_w(uint128_t a, uint128_t b, unsigned bits) { a &= fd_mask(bits); b &= fd_mask(bits); return a > b ? a : b; }
FD_INLINE uint128_t smin_w(uint128_t a, uint128_t b, unsigned bits) { return (sext(a, bits) < sext(b, bits) ? a : b) & fd_mask(bits); }
FD_INLINE uint128_t smax_w(uint128_t a, uint128_t b, unsigned bits) { return (sext(a, bits) > sext(b, bits) ? a : b) & fd_mask(bits); }
FD_INLINE uint128_t addsat_u_w(uint128_t a, uint128_t b, unsigned bits) {
    uint128_t s = (a & fd_mask(bits)) + (b & fd_mask(bits));
    return s > fd_mask(bits) ? fd_mask(bits) : s;
}
FD_INLINE uint128_t subsat_u_w(uint128_t a, uint128_t b, unsigned bits) {
    a &= fd_mask(bits); b &= fd_mask(bits);
    return a > b ? a - b : 0;
}
FD_INLINE uint128_t fd_clamp_s(int128_t v, unsigned bits) {
    int128_t hi = (int128_t)fd_mask(bits - 1), lo = -hi - 1;
    return (uint128_t)(v < lo ? lo : v > hi ? hi : v) & fd_mask(bits);
}
FD_INLINE uint128_t addsat_s_w(uint128_t a, uint128_t b, unsigned bits) { return fd_clamp_s(sext(a, bits) + sext(b, bits), bits); }
FD_INLINE uint128_t subsat_s_w(uint128_t a, uint128_t b, unsigned bits) { return fd_clamp_s(sext(a, bits) - sext(b, bits), bits); }
FD_INLINE uint128_t popcnt_w(uint128_t a, unsigned bits) {
    a &= fd_mask(bits);
    unsigned n = 0;
    for (; a; a &= a - 1) n++;
    return n;
}
FD_INLINE uint128_t clz_w(uint128_t a, unsigned bits) {
    unsigned n = 0;
    while (n < bits && !(a >> (bits - 1 - n) & 1)) n++;
    return n;
}
FD_INLINE uint128_t ctz_w(uint128_t a, unsigned bits) {
    unsigned n = 0;
    while (n < bits && !(a >> n & 1)) n++;
    return n;
}
FD_INLINE uint128_t bswap_w(uint128_t a, unsigned bits) {
    uint128_t r = 0;
    for (unsigned i = 0; i < bits / 8; i++) r = r << 8 | (a >> (8 * i) & 0xff);
    return r;
}
FD_INLINE uint128_t mulhi_u_w(uint128_t a, uint128_t b, unsigned bits) {
    /* bits <= 63: the product fits 126 bits. */
    return ((a & fd_mask(bits)) * (b & fd_mask(bits))) >> bits & fd_mask(bits);
}
FD_INLINE uint128_t mulhi_s_w(uint128_t a, uint128_t b, unsigned bits) {
    return (uint128_t)((sext(a, bits) * sext(b, bits)) >> bits) & fd_mask(bits);
}
FD_INLINE uint128_t truncsat_u_w(uint128_t a, unsigned bits) { return a > fd_mask(bits) ? fd_mask(bits) : a; }
FD_INLINE uint128_t truncsat_s_w(int128_t a, unsigned bits) { return fd_clamp_s(a, bits); }
FD_INLINE uint128_t truncsat_su_w(int128_t a, unsigned bits) {
    return a < 0 ? 0 : (uint128_t)a > fd_mask(bits) ? fd_mask(bits) : (uint128_t)a;
}
FD_INLINE bool add_carry_u_w(uint128_t a, uint128_t b, unsigned bits) {
    return (a & fd_mask(bits)) + (b & fd_mask(bits)) > fd_mask(bits);
}
FD_INLINE bool adc_carry_u_w(uint128_t a, uint128_t b, bool c, unsigned bits) {
    return (a & fd_mask(bits)) + (b & fd_mask(bits)) + c > fd_mask(bits);
}
FD_INLINE bool sub_borrow_u_w(uint128_t a, uint128_t b, unsigned bits) { return (a & fd_mask(bits)) < (b & fd_mask(bits)); }
FD_INLINE bool sbb_borrow_u_w(uint128_t a, uint128_t b, bool c, unsigned bits) {
    return (a & fd_mask(bits)) < (b & fd_mask(bits)) + c;
}
FD_INLINE bool adc_overflow_s_w(uint128_t a, uint128_t b, bool c, unsigned bits) {
    int128_t s = sext(a, bits) + sext(b, bits) + c;
    return s != sext((uint128_t)s, bits);
}
FD_INLINE bool add_overflow_s_w(uint128_t a, uint128_t b, unsigned bits) { return adc_overflow_s_w(a, b, 0, bits); }
FD_INLINE bool sbb_overflow_s_w(uint128_t a, uint128_t b, bool c, unsigned bits) {
    int128_t d = sext(a, bits) - sext(b, bits) - c;
    return d != sext((uint128_t)d, bits);
}
FD_INLINE bool sub_overflow_s_w(uint128_t a, uint128_t b, unsigned bits) { return sbb_overflow_s_w(a, b, 0, bits); }

/* ---- 128 bits ---- */

FD_INT(128, uint128_t, int128_t)

FD_INLINE uint128_t mulhi_u128(uint128_t a, uint128_t b) {
    uint128_t al = (uint64_t)a, ah = a >> 64, bl = (uint64_t)b, bh = b >> 64;
    uint128_t ll = al * bl, lh = al * bh, hl = ah * bl, hh = ah * bh;
    uint128_t mid = (ll >> 64) + (uint64_t)lh + (uint64_t)hl;
    return hh + (lh >> 64) + (hl >> 64) + (mid >> 64);
}
FD_INLINE uint128_t mulhi_s128(uint128_t a, uint128_t b) {
    uint128_t high = mulhi_u128(a, b);
    if ((int128_t)a < 0) high -= b;
    if ((int128_t)b < 0) high -= a;
    return high;
}

/* ---- floats (IR semantics under the default environment; compile with -ffp-contract=off) ---- */

#define FD_FLOAT(F, T, SUFFIX)                                                                     \
    FD_INLINE T F##_abs(T a) { return __builtin_fabs##SUFFIX(a); }                                \
    FD_INLINE T F##_sqrt(T a) { return __builtin_sqrt##SUFFIX(a); }                               \
    FD_INLINE T F##_fma(T a, T b, T c) { return __builtin_fma##SUFFIX(a, b, c); }                 \
    FD_INLINE T F##_round_nearest(T a) { return __builtin_nearbyint##SUFFIX(a); }                 \
    FD_INLINE T F##_round_trunc(T a) { return __builtin_trunc##SUFFIX(a); }                       \
    FD_INLINE T F##_round_floor(T a) { return __builtin_floor##SUFFIX(a); }                       \
    FD_INLINE T F##_round_ceil(T a) { return __builtin_ceil##SUFFIX(a); }                         \
    FD_INLINE T F##_round_away(T a) { return __builtin_round##SUFFIX(a); }                        \
    FD_INLINE bool F##_lessgreater(T a, T b) { return __builtin_islessgreater(a, b); }            \
    FD_INLINE bool F##_unordered(T a, T b) { return __builtin_isunordered(a, b); }               \
    /* x86 MINSS/MAXSS: the second operand when either is a NaN or both are zeros. */            \
    FD_INLINE T F##_min_x86(T a, T b) { return a < b ? a : b; }                                   \
    FD_INLINE T F##_max_x86(T a, T b) { return a > b ? a : b; }                                   \
    FD_INLINE T F##_min_ieee(T a, T b) { return __builtin_isnan(a) || __builtin_isnan(b) ? a + b : __builtin_fmin##SUFFIX(a, b); } \
    FD_INLINE T F##_max_ieee(T a, T b) { return __builtin_isnan(a) || __builtin_isnan(b) ? a + b : __builtin_fmax##SUFFIX(a, b); } \
    FD_INLINE T F##_min_num(T a, T b) { return __builtin_fmin##SUFFIX(a, b); }                    \
    FD_INLINE T F##_max_num(T a, T b) { return __builtin_fmax##SUFFIX(a, b); }
FD_FLOAT(f32, float, f)
FD_FLOAT(f64, double, )

/* Float to integer: round with the named mode; out of range and NaN give the "integer
 * indefinite" value (x86), or with `_sat` the nearest bound and 0 for NaN. */
#define FD_FTOI_MODE(F, FN, W, KIND, T, LO, HI, MAX, INDEF, MODE, ROUND)                           \
    FD_INLINE T F##_to_##KIND##W##_##MODE(FN x) {                                                 \
        FN r = ROUND(x);                                                                         \
        return r >= LO && r < HI ? (T)r : INDEF;                                                 \
    }                                                                                            \
    FD_INLINE T F##_to_##KIND##W##_##MODE##_sat(FN x) {                                           \
        FN r = ROUND(x);                                                                         \
        return __builtin_isnan(r) ? 0 : r < LO ? (T)(LO) : r >= HI ? MAX : (T)r;                           \
    }
#define FD_FTOI(F, FN, W, KIND, T, LO, HI, MAX, INDEF)                                             \
    FD_FTOI_MODE(F, FN, W, KIND, T, LO, HI, MAX, INDEF, trunc, __builtin_trunc)                             \
    FD_FTOI_MODE(F, FN, W, KIND, T, LO, HI, MAX, INDEF, nearest, __builtin_nearbyint)                       \
    FD_FTOI_MODE(F, FN, W, KIND, T, LO, HI, MAX, INDEF, floor, __builtin_floor)                             \
    FD_FTOI_MODE(F, FN, W, KIND, T, LO, HI, MAX, INDEF, ceil, __builtin_ceil)                               \
    FD_FTOI_MODE(F, FN, W, KIND, T, LO, HI, MAX, INDEF, away, __builtin_round)
FD_FTOI(f32, float, 32, i, int32_t, -2147483648.0f, 2147483648.0f, INT32_MAX, INT32_MIN)
FD_FTOI(f64, double, 32, i, int32_t, -2147483648.0, 2147483648.0, INT32_MAX, INT32_MIN)
FD_FTOI(f32, float, 64, i, int64_t, -9223372036854775808.0f, 9223372036854775808.0f, INT64_MAX, INT64_MIN)
FD_FTOI(f64, double, 64, i, int64_t, -9223372036854775808.0, 9223372036854775808.0, INT64_MAX, INT64_MIN)
FD_FTOI(f32, float, 32, u, uint32_t, 0.0f, 4294967296.0f, UINT32_MAX, UINT32_MAX)
FD_FTOI(f64, double, 32, u, uint32_t, 0.0, 4294967296.0, UINT32_MAX, UINT32_MAX)
FD_FTOI(f32, float, 64, u, uint64_t, 0.0f, 18446744073709551616.0f, UINT64_MAX, UINT64_MAX)
FD_FTOI(f64, double, 64, u, uint64_t, 0.0, 18446744073709551616.0, UINT64_MAX, UINT64_MAX)

#endif
