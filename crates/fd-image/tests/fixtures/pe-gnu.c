/* PE32+ fixture linked by GNU ld (mingw style): keeps the COFF symbol table. No imports. */
__declspec(dllexport) int exported_mul(int a, int b) { return a * b; }
int global_counter = 5;
static int local_data[4] = {1, 2, 3, 4};
__attribute__((noinline)) static int local_helper(int x) { return local_data[x & 3] + global_counter; }
__attribute__((noinline)) int with_frame(int x) {
  volatile char buf[300];
  buf[0] = (char)x;
  return buf[0] + local_helper(x);
}
int (*const handlers[])(int) = { local_helper, with_frame };
void entry(void) { global_counter = handlers[global_counter & 1](exported_mul(3, 4)); for (;;) {} }
