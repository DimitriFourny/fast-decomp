# The fixture of crates/fd-pipeline/tests/expr_idioms.rs: how values MSVC passes and indexes print
# (EMIT.md section 6, "Narrow values"; DATA.md section 2, "Strings"). Hand-written because no
# compiler on the build machine emits MSVC's shapes. Built with
#   zig cc -target x86_64-windows-gnu -g0 -nostdlib -shared -Wl,--export-all-symbols \
#       -Wl,--no-entry -o expr_idioms.dll expr_idioms.s
        .intel_syntax noprefix
        .text

# --- a byte argument (EMIT.md, "Narrow values") ----------------------------------------------
# Takes a bool in r9b. It homes the byte, then calls through its first argument's vtable while
# r9 still holds the entry value: the unknown callee may read r9, so no width is proven; the
# body itself reads the byte only (its presented parameter is 8 bits wide).
        .globl  takes_flag
takes_flag:
        push    rbx
        sub     rsp, 0x20
        mov     byte ptr [rsp + 0x48], r9b
        movzx   ebx, r9b
        mov     rax, [rcx]
        call    qword ptr [rax + 8]
        mov     eax, ebx
        add     rsp, 0x20
        pop     rbx
        ret

# MSVC's `mov r9b, 1` after a call that left r9 clobbered.
        .globl  calls_flag
calls_flag:
        push    rbx
        sub     rsp, 0x20
        mov     rbx, rcx
        call    qword ptr [rcx]
        mov     rcx, rbx
        xor     edx, edx
        xor     r8d, r8d
        mov     r9b, 1
        call    takes_flag
        add     rsp, 0x20
        pop     rbx
        ret

# The same through a virtual call: the argument list is a guess (`likely`), and so is the width.
        .globl  calls_virtual_flag
calls_virtual_flag:
        push    rbx
        sub     rsp, 0x20
        mov     rbx, rcx
        call    qword ptr [rcx]
        mov     rcx, rbx
        mov     rax, [rbx]
        mov     dl, 1
        call    qword ptr [rax + 8]
        add     rsp, 0x20
        pop     rbx
        ret

# A callee that reads the whole register: the caller's upper bits are real.
        .globl  takes_word
takes_word:
        lea     rax, [rcx + rdx]
        ret

        .globl  calls_word
calls_word:
        push    rbx
        sub     rsp, 0x20
        mov     rbx, rcx
        call    qword ptr [rcx]
        mov     rcx, rbx
        mov     dl, 1
        call    takes_word
        add     rsp, 0x20
        pop     rbx
        ret

# --- floating-point arguments (EMIT.md section 2, "Constants") --------------------------------
# float scale_f(void *p, float f): f + f.
        .globl  scale_f
scale_f:
        movaps  xmm0, xmm1
        addss   xmm0, xmm1
        ret

# double scale_d(void *p, double d): d + d.
        .globl  scale_d
scale_d:
        movapd  xmm0, xmm1
        addsd   xmm0, xmm1
        ret

# Passes 1.0f, then 64.0, then a double NaN with a payload.
        .globl  calls_scale
calls_scale:
        push    rbx
        sub     rsp, 0x20
        mov     rbx, rcx
        movss   xmm1, dword ptr [rip + one_f]
        call    scale_f
        mov     rcx, rbx
        movsd   xmm1, qword ptr [rip + sixty_four]
        call    scale_d
        mov     rcx, rbx
        movsd   xmm1, qword ptr [rip + nan_payload]
        call    scale_d
        add     rsp, 0x20
        pop     rbx
        ret

# --- a table whose first bytes happen to be text (DATA.md, "Strings") -------------------------
# uint32_t table_entry(uint64_t i): the 32-bit entry i of a table that starts with "rB\0\0".
        .globl  table_entry
table_entry:
        lea     rax, [rip + table]
        mov     eax, dword ptr [rax + rcx*4]
        ret

# const char *greeting(void): a string returned (no evidence either way: its bytes are text).
        .globl  greeting
greeting:
        lea     rax, [rip + hello]
        ret

        .section .rdata, "dr"
        .p2align 3
sixty_four:
        .quad   0x4050000000000000
nan_payload:
        .quad   0x7ff8000000000123
one_f:
        .long   0x3f800000
        .p2align 4
table:
        .byte   0x72, 0x42, 0x00, 0x00, 0x10, 0x27, 0x00, 0x00, 0x20, 0x4e, 0x00, 0x00, 0x30, 0x75, 0x00, 0x00
hello:
        .asciz  "hello, world"
