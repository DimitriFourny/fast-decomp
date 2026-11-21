/* ELF fixture. The tests build it with the host cc in several link variants (PIE, non-PIE,
   IBT PLT, no PLT, RELR, shared, static, stripped) and compare the loader with binutils. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void optional_hook(void) __attribute__((weak)); /* weak undefined: an import that may be absent */
__thread int tls_counter = 5;                          /* .tdata */
__thread int tls_zero;                                 /* .tbss */
int exported_global = 11;
static int local_values[4] = {1, 2, 3, 4};

__attribute__((noinline)) static int square(int x) { return x * x; }
__attribute__((noinline)) static int negate(int x) { return -x; }
__attribute__((noinline)) int exported_sum(int a, int b) { return a + b + local_values[a & 3]; }
static int (*const table[])(int) = {square, negate}; /* relative relocations in a PIE */

static void release(char **p) { free(*p); }
static int (*volatile indirect)(int) = negate;
/* With -fexceptions the cleanup needs a landing pad around a call that may throw (an indirect
   call may): the FDE gets an LSDA. */
__attribute__((noinline)) int with_cleanup(int n) {
  char *buf __attribute__((cleanup(release))) = malloc(16);
  snprintf(buf, 16, "%d", indirect(n));
  return (int)strlen(buf) + exported_sum(n, 1);
}

__attribute__((constructor)) static void at_startup(void) { exported_global += 1; }
__attribute__((destructor)) static void at_exit_time(void) { exported_global -= 1; }

int main(int argc, char **argv) {
  if (optional_hook) optional_hook();
  tls_counter += argc;
  tls_zero = tls_counter;
  fprintf(stdout, "%d %zu\n", table[argc & 1](with_cleanup(tls_zero)), strlen(argv[0]));
  if (argc > 7) abort();
  return 0;
}
