/* The fixture of `the_export_does_not_depend_on_which_callees_are_done` (crates/fd-pipeline/
 * src/tests.rs, built by the test with the host cc): two functions calling each other (one
 * call-graph component). `g` hands its own `c` on, untouched, to `f`, which does not read it:
 * the prepared-register guess of the call passes it, the presented list of `f`'s parameters does
 * not, so a first text of `g` printed before `f` was done is printed again by the second pass. */
#include <stdio.h>

__attribute__((noipa)) static long f(long a, long b, long unused, long d);

__attribute__((noipa)) static long g(long a, long b, long c, long d) {
    if (a <= 0) {
        return b + d + c;
    }
    return f(a - 1, b * 3, c, (b & 1) ? 23 : 6) * 7;
}

__attribute__((noipa)) static long f(long a, long b, long unused, long d) {
    (void)unused;
    if (a <= 0) {
        return b - d;
    }
    return g(a - 1, b + 1, a, d * 5) * 2 + 1;
}

int main(int argc, char **argv) {
    printf("%ld %s\n", f(argc, 2, 3, 4), argv[0]);
    return 0;
}
