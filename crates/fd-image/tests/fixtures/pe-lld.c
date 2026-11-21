/* Small PE32+ fixture linked by lld: no CRT, KERNEL32 imports, two exports, a TLS directory with
   one callback, a relocated function-pointer table, unwind info with and without a frame. */
typedef unsigned long DWORD;
typedef void *HANDLE;
__declspec(dllimport) HANDLE __stdcall GetStdHandle(DWORD);
__declspec(dllimport) int __stdcall WriteFile(HANDLE, const void *, DWORD, DWORD *, void *);
__declspec(dllimport) void __stdcall ExitProcess(unsigned);
__declspec(dllimport) DWORD __stdcall GetTickCount(void);

/* What the mingw CRT (tlssup.c) normally provides: the bounds of the TLS template, the callback
   array and the directory the linker points the TLS data directory at. */
int _tls_index;
__attribute__((section(".tls"))) char _tls_start = 0;
__attribute__((section(".tls$ZZZ"))) char _tls_end = 0;
__thread int tls_value = 42;
static void __stdcall tls_callback(void *module, DWORD reason, void *reserved) {
  (void)module;
  (void)reserved;
  if (reason == 99) ExitProcess(3);
}
__attribute__((section(".CRT$XLB"))) void(__stdcall *xl_b)(void *, DWORD, void *) = tls_callback;
__attribute__((section(".CRT$XLZ"))) void(__stdcall *xl_z)(void *, DWORD, void *) = 0;
struct tls_dir {
  void *start, *end;
  int *index;
  void *callbacks;
  DWORD zero_fill, characteristics;
};
__attribute__((section(".rdata$T"))) const struct tls_dir _tls_used = {&_tls_start, &_tls_end, &_tls_index, &xl_b, 0, 0};

__declspec(dllexport) int exported_add(int a, int b) { return a + b; }
__declspec(dllexport) int exported_value = 7;

__attribute__((noinline)) static int square(int x) { return x * x; }
__attribute__((noinline)) static int negate(int x) { return -x; }
__attribute__((noinline)) static int big_frame(int x) {
  volatile char buf[600];
  buf[0] = (char)x;
  buf[599] = buf[0];
  return buf[599] + square(x);
}
static int (*const table[])(int) = {square, negate, big_frame};

void entry(void) {
  DWORD written, tick = GetTickCount();
  tls_value += (int)tick;
  int v = table[tick % 3](exported_add(tls_value, exported_value));
  WriteFile(GetStdHandle((DWORD)-11), "hi\n", 3, &written, 0);
  ExitProcess((unsigned)v);
}
