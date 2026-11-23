// A sampling profiler for fast-decomp without perf: runs a command under ptrace, interrupts all its
// threads every INTERVAL microseconds and records, for each thread inside the executable, the
// instruction pointer and the return addresses found by walking the frame-pointer chain (build
// with RUSTFLAGS="-C force-frame-pointers=yes"); a thread in a library function (memcpy, malloc,
// a futex wait) is recorded as "lib" followed by its caller. Offsets are from the executable's load
// base; scripts/sampler/report.py symbolises them with addr2line. docs/internals/PERF.md has the recipe.
//
// usage: gcc -O2 -o sampler scripts/sampler/sampler.c
//        sampler INTERVAL_US OUT -- fast-decomp bench FILE --jobs 6
// SAMPLER_ROUNDS=1 prefixes each line with its sampling round (to find serial phases).
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define MAXT 256
static pid_t tids[MAXT];
static int ntids;
static int interrupted[MAXT];
static unsigned long lo, hi, base;

static int find(pid_t t) {
    for (int i = 0; i < ntids; i++)
        if (tids[i] == t) return i;
    return -1;
}

static void read_maps(pid_t pid) {
    char path[64], exe[4096], line[8192];
    snprintf(path, sizeof path, "/proc/%d/exe", pid);
    ssize_t n = readlink(path, exe, sizeof exe - 1);
    if (n < 0) return;
    exe[n] = 0;
    snprintf(path, sizeof path, "/proc/%d/maps", pid);
    FILE *f = fopen(path, "r");
    if (!f) return;
    lo = ~0UL; hi = 0; base = ~0UL;
    while (fgets(line, sizeof line, f)) {
        unsigned long a, b, off;
        char perms[8], name[4096] = "";
        if (sscanf(line, "%lx-%lx %7s %lx %*s %*s %4095s", &a, &b, perms, &off, name) < 4) continue;
        if (strcmp(name, exe) != 0) continue;
        if (off == 0 && a < base) base = a;
        if (perms[2] == 'x') { if (a < lo) lo = a; if (b > hi) hi = b; }
    }
    fclose(f);
}

/// Appends the return addresses of the frame-pointer chain from `fp` that lie in the executable.
static void walk(FILE *out, pid_t t, unsigned long fp) {
    for (int depth = 0; depth < 96 && fp; depth++) {
        unsigned long frame[2]; // [rbp] = the caller's rbp, [rbp + 8] = the return address
        struct iovec local = {frame, sizeof frame}, remote = {(void *)fp, sizeof frame};
        if (process_vm_readv(t, &local, 1, &remote, 1, 0) != sizeof frame) break;
        if (frame[1] >= lo && frame[1] < hi) fprintf(out, " %lx", frame[1] - 1 - base);
        if (frame[0] <= fp) break;
        fp = frame[0];
    }
    fputc('\n', out);
}

int main(int argc, char **argv) {
    if (argc < 5 || strcmp(argv[3], "--") != 0) {
        fprintf(stderr, "usage: sampler INTERVAL_US OUT -- cmd args...\n");
        return 2;
    }
    long interval = atol(argv[1]);
    int with_rounds = getenv("SAMPLER_ROUNDS") != NULL;
    FILE *out = fopen(argv[2], "w");
    if (!out) { perror(argv[2]); return 2; }
    pid_t child = fork();
    if (child == 0) {
        execvp(argv[4], argv + 4);
        _exit(127);
    }
    // Attach once the command runs its own executable: every thread that exists now, the later
    // ones through PTRACE_O_TRACECLONE.
    usleep(20000);
    read_maps(child);
    char cmd[64];
    snprintf(cmd, sizeof cmd, "ls /proc/%d/task", child);
    FILE *p = popen(cmd, "r");
    int t0;
    while (p && fscanf(p, "%d", &t0) == 1) {
        if (ptrace(PTRACE_SEIZE, t0, 0, PTRACE_O_TRACECLONE | PTRACE_O_EXITKILL) == 0 && ntids < MAXT)
            tids[ntids++] = t0;
    }
    if (p) pclose(p);
    int st;
    long samples = 0, outside = 0, rounds = 0;
    for (;;) {
        struct timespec ts = {interval / 1000000, (interval % 1000000) * 1000};
        nanosleep(&ts, NULL);
        int pending = 0;
        rounds++;
        for (int i = 0; i < ntids; i++) {
            interrupted[i] = ptrace(PTRACE_INTERRUPT, tids[i], 0, 0) == 0;
            pending += interrupted[i];
        }
        while (pending > 0 || ntids == 0) {
            pid_t t = waitpid(-1, &st, __WALL);
            if (t < 0) { if (errno == EINTR) continue; goto done; }
            int i = find(t);
            if (WIFEXITED(st) || WIFSIGNALED(st)) {
                if (i >= 0) {
                    if (interrupted[i]) pending--;
                    tids[i] = tids[ntids - 1]; interrupted[i] = interrupted[ntids - 1]; ntids--;
                }
                if (t == child) goto done;
                continue;
            }
            if (!WIFSTOPPED(st)) continue;
            int event = st >> 16;
            if (event == PTRACE_EVENT_CLONE) {
                unsigned long nt;
                ptrace(PTRACE_GETEVENTMSG, t, 0, &nt);
                if (find((pid_t)nt) < 0 && ntids < MAXT) { tids[ntids] = (pid_t)nt; interrupted[ntids] = 0; ntids++; }
                ptrace(PTRACE_CONT, t, 0, 0);
                continue;
            }
            if (event != PTRACE_EVENT_STOP) {
                // A signal-delivery stop: pass the signal on.
                ptrace(PTRACE_CONT, t, 0, WSTOPSIG(st));
                continue;
            }
            struct user_regs_struct r;
            if (i >= 0 && interrupted[i] && ptrace(PTRACE_GETREGS, t, 0, &r) == 0) {
                interrupted[i] = 0;
                pending--;
                samples++;
                unsigned long ret = 0;
                if (r.rip < lo || r.rip >= hi) {
                    // A library leaf (memcpy, malloc, a futex wait): its caller's return address
                    // is usually still at the top of the stack.
                    struct iovec local = {&ret, sizeof ret}, remote = {(void *)r.rsp, sizeof ret};
                    if (process_vm_readv(t, &local, 1, &remote, 1, 0) != sizeof ret) ret = 0;
                }
                if (with_rounds) fprintf(out, "r%ld ", rounds);
                if (r.rip >= lo && r.rip < hi) {
                    fprintf(out, "%lx", (unsigned long)r.rip - base);
                    walk(out, t, r.rbp);
                } else if (ret >= lo && ret < hi) {
                    fprintf(out, "lib %lx", ret - 1 - base);
                    walk(out, t, r.rbp);
                } else {
                    fprintf(out, "lib\n");
                    outside++;
                }
            } else if (i >= 0 && interrupted[i]) {
                interrupted[i] = 0;
                pending--;
            }
            ptrace(PTRACE_CONT, t, 0, 0);
        }
    }
done:
    fclose(out);
    fprintf(stderr, "sampler: %ld samples, %ld with no caller in the executable\n", samples, outside);
    return 0;
}
