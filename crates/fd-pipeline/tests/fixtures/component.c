/* The fixture of crates/fd-pipeline/tests/component.rs (built by the test with the host cc): two
 * functions calling each other (one call-graph component: each call is lifted with the ABI's
 * defaults), `odd` handing its `extra` on, untouched, to `even`. */
#include <stdio.h>

__attribute__((noipa)) static long odd(long n, long *count, long extra);

__attribute__((noipa)) static long even(long n, long *count, long extra) {
    if (n <= 0) {
        return extra;
    }
    *count += 1;
    return odd(n - 1, count, extra) + 1;
}

__attribute__((noipa)) static long odd(long n, long *count, long extra) {
    if (n <= 0) {
        return 0;
    }
    return even(n - 1, count, extra) * 2;
}

int main(int argc, char **argv) {
    long count = 0;
    long r = even(argc, &count, 5);
    printf("%ld %ld %s\n", r, count, argv[0]);
    return 0;
}
