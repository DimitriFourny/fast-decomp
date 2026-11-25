/* The fixture of crates/fd-pipeline/tests/result_demand.rs (built by the test with the host cc):
 * results only a variadic call reads, and results nobody reads. */
#include <stdio.h>

struct vec {
    double *begin, *end;
};

/* `clamp_sum<double>` of corpus/small/cpp.cpp: a floating-point result whose only caller passes
 * it to printf. */
__attribute__((noipa)) static double clamp_sum(const struct vec *v, double lo, double hi) {
    double s = 0;
    for (double *p = v->begin; p != v->end; p++) {
        double x = *p < lo ? lo : *p;
        s += x > hi ? hi : x;
    }
    return s;
}

/* A sum nobody reads: computed for the result all the same. */
__attribute__((noipa)) static long count_odd(const long *p, long n) {
    long odd = 0;
    for (long i = 0; i < n; i++) {
        odd += p[i] & 1;
    }
    return odd;
}

int main(int argc, char **argv) {
    double values[4] = {argc, 2.5, 7, -1};
    struct vec v = {values, values + 4};
    long numbers[3] = {argc, (long)argv, 3};
    count_odd(numbers, 3);
    printf("%f\n", clamp_sum(&v, 0.5, 3.0));
    return 0;
}
