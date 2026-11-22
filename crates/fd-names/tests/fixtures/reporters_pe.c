/* The PE fixture of crates/fd-names/tests/reporters.rs: Win64 reporter calls with stack
 * arguments (the function's name is the sixth argument, past the four registers) and the
 * mingw CRT's wide assertion (`_wassert(L"expr", L"file", line)` under UNICODE).
 *
 * Built with:
 *   zig cc -target x86_64-windows-gnu -O2 -g0 -UNDEBUG -DUNICODE -D_UNICODE -s \
 *       -o reporters_pe.exe reporters_pe.c
 * (and the .pdb zig writes beside it deleted).
 */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>

__attribute__((noinline)) void log_failure(int level, int code, const char *file, int line, int flags,
                                           const char *function, const char *message) {
    fprintf(stderr, "%d %d %s:%d %x %s: %s\n", level, code, file, line, flags, function, message);
}

#define FAIL_IF(cond, ret)                                                            \
    do {                                                                              \
        if (__builtin_expect(!!(cond), 0)) {                                          \
            log_failure(2, 7, __FILE__, __LINE__, 0, __func__, "failed: " #cond);     \
            return ret;                                                               \
        }                                                                             \
    } while (0)

__attribute__((noinline)) int parse_digit(const char *s) {
    FAIL_IF(s == NULL, -1);
    FAIL_IF(*s < '0' || *s > '9', -1);
    return *s - '0';
}

__attribute__((noinline)) int checked_div(int a, int b) {
    FAIL_IF(b == 0, 0);
    assert(b != -1 || a != -2147483647 - 1);
    return a / b;
}

__attribute__((noinline)) int table_get(const int *t, int n, int i) {
    assert(t != NULL);
    assert(i >= 0 && i < n);
    return t[i];
}

__attribute__((noinline)) int table_sum(const int *t, int n) {
    FAIL_IF(t == NULL, 0);
    assert(n >= 0);
    int s = 0;
    for (int i = 0; i < n; i++) {
        s += t[i];
    }
    return s;
}

__attribute__((noinline)) int clamp_value(int v, int lo, int hi) {
    FAIL_IF(lo > hi, lo);
    assert(lo <= hi);
    return v < lo ? lo : (v > hi ? hi : v);
}

int main(int argc, char **argv) {
    int t[3] = {argc, 2, 3};
    int r = parse_digit(argc > 1 ? argv[1] : "4") + checked_div(10, argc) + table_get(t, 3, argc % 3);
    r += table_sum(t, 3) + clamp_value(r, 0, 100);
    printf("%d\n", r);
    return 0;
}
