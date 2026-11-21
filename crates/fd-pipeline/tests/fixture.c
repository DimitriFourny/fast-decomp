// Test fixture of fd-pipeline and fd-cli: recursion, mutual recursion, a cycle of three, a
// switch, loops, a string literal, a noreturn call, an indirect call. Compiled by the tests with
// the host cc (fd_testkit::cc::compile_c), -O2 and -O0.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

const char banner[] = "hello pipeline fixture";

__attribute__((noinline)) long fact(long n) { return n <= 1 ? 1 : n * fact(n - 1); }

__attribute__((noinline)) int is_odd(unsigned n);
__attribute__((noinline)) int is_even(unsigned n) { return n == 0 ? 1 : is_odd(n - 1); }
__attribute__((noinline)) int is_odd(unsigned n) { return n == 0 ? 0 : is_even(n - 1); }

__attribute__((noinline)) int ring_b(int n);
__attribute__((noinline)) int ring_c(int n);
__attribute__((noinline)) int ring_a(int n) { return n <= 0 ? 0 : 1 + ring_b(n - 1); }
__attribute__((noinline)) int ring_b(int n) { return n <= 0 ? 1 : 2 + ring_c(n - 1); }
__attribute__((noinline)) int ring_c(int n) { return n <= 0 ? 2 : 3 + ring_a(n - 2); }

__attribute__((noinline)) int classify(int x) {
    switch (x) {
    case 0: return 10;
    case 1: return 21;
    case 2: return 32;
    case 3: return 43;
    case 4: return 54;
    case 5: return 65;
    case 6: return 76;
    default: return -1;
    }
}

__attribute__((noinline)) unsigned checksum(const char *s) {
    unsigned h = 5381;
    while (*s) h = h * 33 + (unsigned char)*s++;
    return h;
}

__attribute__((noinline)) void die(const char *why) {
    fprintf(stderr, "fatal: %s\n", why);
    abort();
}

__attribute__((noinline)) int apply(int (*f)(int), int x) { return f(x) + 1; }

__attribute__((noinline)) long sum_matrix(const long *m, int rows, int cols) {
    long total = 0;
    for (int i = 0; i < rows; i++)
        for (int j = 0; j < cols; j++)
            if (m[i * cols + j] > 0) total += m[i * cols + j];
    return total;
}

int main(int argc, char **argv) {
    long m[6] = {1, -2, 3, 4, -5, 6};
    if (argc > 5) die("too many arguments");
    int x = argc > 1 ? atoi(argv[1]) : 3;
    printf("%s %ld %d %d %d %u %d %ld\n", banner, fact(x), is_even((unsigned)x), ring_a(x), classify(x),
           checksum(argc > 2 ? argv[2] : banner), apply(classify, x), sum_matrix(m, 2, 3));
    return (int)strlen(banner) - 22;
}
