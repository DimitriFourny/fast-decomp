# The fixture of crates/fd-pipeline/tests/msvc_sigs.rs: the prologues, epilogues and calls
# MSVC emits for Windows x64 that the interface stage must read as they are (INTERFACE.md
# sections 2, 3 and 5; STACK.md sections 3 and 5). Hand-written because no compiler on the build
# machine emits MSVC's shapes. Built with
#   zig cc -target x86_64-windows-gnu -g0 -nostdlib -shared -Wl,--export-all-symbols \
#       -Wl,--no-entry -o msvc_sigs.dll msvc_sigs.s
        .intel_syntax noprefix
        .text

# --- a callee-saved register a callee preserves (class 1) ------------------------------------
# Reads rbp: its summary lists it, so a caller's frame pointer goes into the call's snapshot.
        .globl  reads_rbp
reads_rbp:
        mov     rax, [rcx]
        add     rax, rbp
        ret

# MSVC's frame: the registers pushed, then `mov rbp, rsp`: rbp is the address of r15's save slot.
# r15 is restored at the return and must be called preserved.
        .globl  framed
framed:
        push    rbp
        push    r15
        mov     rbp, rsp
        sub     rsp, 0x30
        mov     r15, rcx
        lea     rcx, [rbp-0x10]
        mov     [rbp-0x10], rdx
        call    reads_rbp
        add     rax, r15
        add     rsp, 0x30
        pop     r15
        pop     rbp
        ret

# Keeps a counter in r15 across the call of `framed`: the text must use it, not an output of
# the call.
        .globl  keeps_r15
keeps_r15:
        push    r15
        sub     rsp, 0x20
        mov     r15, rcx
        imul    r15, rdx
        call    framed
        add     rax, r15
        add     rsp, 0x20
        pop     r15
        ret

# Returns with rbx changed: a proven violation, which a caller must see as an output.
        .globl  changes_rbx
changes_rbx:
        lea     rbx, [rcx+rcx*2]
        mov     rax, rdx
        ret

        .globl  reads_changed_rbx
reads_changed_rbx:
        push    rbx
        sub     rsp, 0x20
        call    changes_rbx
        add     rax, rbx
        add     rsp, 0x20
        pop     rbx
        ret

# --- results (class 2) ----------------------------------------------------------------------
        .globl  value7
value7:
        mov     eax, [rcx]
        imul    eax, eax, 7
        ret

# `call f; ret` with rax left by the callee and nobody reading it: void.
        .globl  leaves_callee_result
leaves_callee_result:
        sub     rsp, 0x28
        inc     dword ptr [rcx+4]
        call    value7
        add     rsp, 0x28
        ret

# The same code, and a caller that reads rax: the value.
        .globl  passes_callee_result
passes_callee_result:
        sub     rsp, 0x28
        inc     dword ptr [rcx+8]
        call    value7
        add     rsp, 0x28
        ret

        .globl  uses_passed_result
uses_passed_result:
        sub     rsp, 0x28
        call    passes_callee_result
        lea     eax, [rax+rax*4]
        add     rsp, 0x28
        ret

# A constructor: stores through rcx and returns it. No caller reads rax; it is still returned.
        .globl  ctor
ctor:
        mov     [rcx], rdx
        mov     qword ptr [rcx+8], 0
        mov     rax, rcx
        ret

        .globl  ignores_ctor
ignores_ctor:
        sub     rsp, 0x38
        lea     rcx, [rsp+0x20]
        call    ctor
        mov     eax, [rsp+0x20]
        add     rsp, 0x38
        ret

# The result of the first call kept in rbx across the second and moved back: returned.
        .globl  moved_back
moved_back:
        push    rbx
        sub     rsp, 0x20
        call    value7
        mov     ebx, eax
        mov     [rcx+12], eax
        call    leaves_callee_result
        mov     eax, ebx
        add     rsp, 0x20
        pop     rbx
        ret

# --- MSVC's variadic prologue (class 3) -----------------------------------------------------
        .globl  takes_va_list
takes_va_list:
        mov     rax, [rdx]
        add     rax, [rdx+8]
        add     rax, rcx
        ret

# void log1(const char *fmt, ...): all four registers homed, va_list = &home[1].
        .globl  log1
log1:
        mov     [rsp+0x08], rcx
        mov     [rsp+0x10], rdx
        mov     [rsp+0x18], r8
        mov     [rsp+0x20], r9
        sub     rsp, 0x28
        lea     rdx, [rsp+0x38]
        call    takes_va_list
        add     rsp, 0x28
        ret

# Calls log1 with one argument and leaves r8 and r9 alone: it has one parameter, not four.
        .globl  calls_log1
calls_log1:
        sub     rsp, 0x28
        mov     edx, 5
        call    log1
        add     rsp, 0x28
        ret

# --- a tail call with stack arguments (class 6) ---------------------------------------------
        .globl  six
six:
        lea     rax, [rcx+rdx]
        add     rax, r8
        add     rax, r9
        add     rax, [rsp+0x28]
        add     rax, [rsp+0x30]
        ret

# six(a, b, c, d, e + 1, f) by a jump: the fifth argument is written into the function's own
# fifth slot, the sixth is passed on.
        .globl  jumps_to_six
jumps_to_six:
        mov     rax, [rsp+0x28]
        inc     rax
        mov     [rsp+0x28], rax
        jmp     six
