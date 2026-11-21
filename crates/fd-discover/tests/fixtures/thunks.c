/* A PE x86-64 image with import thunks, calls through the IAT, a noreturn import, a jump table
   and an entry point, without the C runtime.
   Build (zig 0.17 as cross compiler):
     zig cc -target x86_64-windows-gnu -O2 -g0 -nostdlib -fno-stack-protector \
         -Wl,-e,entry -o thunks.exe thunks.c -lkernel32 */
__declspec(dllimport) void __stdcall ExitProcess(unsigned code);
__declspec(dllimport) unsigned __stdcall GetTickCount(void);
/* Not declared dllimport: the linker routes these through `jmp [__imp_X]` thunks. */
void __stdcall Sleep(unsigned ms);
unsigned __stdcall GetCurrentProcessId(void);
__attribute__((noreturn)) void __stdcall ExitThread(unsigned code);

__attribute__((noinline)) static void fail(unsigned code) {
    Sleep(code);
    ExitThread(code);
}

__attribute__((noinline)) unsigned pick(unsigned x, unsigned y) {
    switch (x) {
    case 0: return y + GetTickCount();
    case 1: return y * 3;
    case 2: return y - 7;
    case 3: return y ^ GetCurrentProcessId();
    case 4: return y << 2;
    case 5: return y / 3;
    default: return 0;
    }
}

__attribute__((noinline)) unsigned checked(unsigned x) {
    if (x > 1000) fail(x);
    return pick(x & 7, x);
}

void entry(void) {
    unsigned v = checked(GetTickCount());
    ExitProcess(v);
}
