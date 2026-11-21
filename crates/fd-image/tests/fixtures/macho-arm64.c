/* Small Mach-O arm64 fixture: libSystem imports through stubs and the GOT, a weak import,
   a rebased function-pointer table, a constructor and a destructor, exported and local symbols. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern int getentropy(void *, size_t) __attribute__((weak_import));

int exported_counter = 3;
static int local_values[4] = {1, 2, 3, 4};

__attribute__((noinline)) static int square(int x) { return x * x; }
__attribute__((noinline)) static int negate(int x) { return -x; }
__attribute__((noinline)) int exported_sum(int a, int b) { return a + b + local_values[a & 3]; }
static int (*const table[])(int) = {square, negate};

__attribute__((constructor)) void at_startup(void) { exported_counter += 1; }
__attribute__((destructor)) void at_shutdown(void) { exported_counter -= 1; }

int main(int argc, char **argv) {
  char buf[16];
  FILE *err = stderr; /* a data import: resolved through the GOT */
  if (getentropy != 0 && getentropy(buf, sizeof buf) != 0) abort();
  fprintf(err, "%d %zu\n", table[argc & 1](exported_sum(argc, exported_counter)), strlen(argv[0]));
  return 0;
}
