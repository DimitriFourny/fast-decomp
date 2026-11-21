/* Functions whose compiled shape the discovery rules are about: a noreturn wrapper around an
   import and callers that end in it, a jump table whose default case gcc moves to a frameless
   cold part, a cold part entered with its function's frame, and a function reached only through
   a pointer. Built by tests/compiled.rs with the host cc. */
#include <stdio.h>
#include <stdlib.h>

__attribute__((noinline, noclone)) void die(const char *message) {
    fputs(message, stderr);
    abort();
}

__attribute__((noinline)) int checked(int x) {
    if (x < 0)
        die("negative\n");
    return x * 2;
}

__attribute__((noinline)) int pick(int x, int y) {
    switch (x) {
    case 0: return y + 1;
    case 1: return y * 3;
    case 2: return y - 7;
    case 3: return y ^ 5;
    case 4: return y << 2;
    case 5: return y / 3;
    default: return 0;
    }
}

extern int consume(const int *values, int count);

__attribute__((cold, noinline)) void report(long first, int count, long second) {
    fprintf(stderr, "bad value %ld of %d, second %ld\n", first, count, second);
    abort();
}

__attribute__((noinline)) long sum(const int *values, int count, long *squares) {
    long first = consume(values, count);
    long second = consume(values + 1, count);
    if (first < 0)
        report(first, count, second);
    squares[0] = first * first;
    return first + second + consume(values + 2, count);
}

__attribute__((noinline)) int consume(const int *values, int count) { return values[0] + count; }

static int by_pointer(int x) { return x + 41; }
int (*volatile indirect)(int) = by_pointer;

int main(int argc, char **argv) {
    int values[4] = {argc, 2, 3, 4};
    long squares[4];
    (void)argv;
    return checked(argc) + pick(argc, 5) + (int)sum(values, 4, squares) + indirect(argc);
}
