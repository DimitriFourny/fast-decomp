/* The fixture of crates/fd-pipeline/tests/stack_params.rs: parameters passed on the stack in
 * every form the text must print exactly (System V: from the seventh integer parameter on;
 * Win64: from the fifth). Each function is decompiled, the text compiled with the host gcc and
 * run against this source compiled natively.
 *
 * The PE builds (Win64) are committed beside this file:
 *   zig cc -target x86_64-windows-gnu -O2 -g0 -fno-sanitize=all -nostdlib -shared -o stack_params_O2.dll stack_params.c
 *   zig cc -target x86_64-windows-gnu -O0 -g0 -fno-sanitize=all -nostdlib -shared -o stack_params_O0.dll stack_params.c
 * (and the .pdb and .lib zig writes beside them deleted). The ELF builds are made by the test.
 */
#ifdef _WIN32
#define EXPORT __declspec(dllexport)
int __stdcall DllMainCRTStartup(void *module, unsigned reason, void *reserved) {
    (void)module, (void)reason, (void)reserved;
    return 1;
}
#else
#define EXPORT
#endif
#if defined(__clang__)
#define NOINLINE __attribute__((noinline))
#else
#define NOINLINE __attribute__((noinline, noclone))
#endif
/* 64 bits on both ABIs (Win64's `long` is 32). */
typedef long long i64;

/* Nine parameters of mixed widths: a byte, a short and an int on the stack. */
EXPORT NOINLINE i64 mix9(i64 a, int b, short c, signed char d, i64 e, int f, int g, unsigned char h, short i) {
    return a + b * 3 + c * 5 + d * 7 + e * 11 + f * 13 + g * 17 + h * 19 + i * 23;
}

/* One stack parameter read as a byte and as an int. */
EXPORT NOINLINE i64 parts9(i64 a, i64 b, i64 c, i64 d, i64 e, i64 f, int g, int h, i64 i) {
    unsigned char low = *(volatile unsigned char *)&g;
    return low * 1000 + g * 3 + h + i - a + b - c + d - e + f;
}

EXPORT NOINLINE i64 bump(int *p) {
    *p += 3;
    return *p * 2LL;
}

/* A stack parameter's address passed to a callee, and a stack parameter written. */
EXPORT NOINLINE i64 addr9(i64 a, i64 b, i64 c, i64 d, i64 e, i64 f, int g, signed char h, int i) {
    i64 r = bump(&g);
    h = (signed char)(h ^ r);
    return r + g + h * 5 + i + a + b + c + d + e + f;
}

/* A structure passed by value: in memory on System V (three words), by reference on Win64. */
struct Three {
    i64 x, y, z;
};

EXPORT NOINLINE i64 byval(i64 a, i64 b, i64 c, i64 d, i64 e, i64 f, struct Three s, short t) {
    return s.x * 3 + s.y * 5 + s.z * 7 + t + a + b + c + d + e + f;
}

/* Two stack parameters copied together (one 16-byte move on some compilers). */
struct Pair {
    i64 lo, hi;
};

EXPORT NOINLINE i64 pair_sum(const struct Pair *p) {
    return p->lo * 3 + p->hi;
}

EXPORT NOINLINE i64 copy9(struct Pair *out, i64 b, i64 c, i64 d, i64 e, i64 f, i64 g, i64 h, int i) {
    *out = (struct Pair){g, h};
    return pair_sum(out) + i + b + c + d + e + f;
}

/* Register parameters the function does not read before the stack ones: the declaration keeps
 * their positions (Win64: `d` in r9 and `f` on the stack unused; System V: `d` in rcx and `f`
 * in r9 unused, `g` on the stack). */
EXPORT NOINLINE i64 skip7(i64 a, i64 b, i64 c, i64 d, i64 e, i64 f, i64 g) {
    (void)d, (void)f;
    return a * 3 + b - c * 5 + e * 7 - g * 11;
}
