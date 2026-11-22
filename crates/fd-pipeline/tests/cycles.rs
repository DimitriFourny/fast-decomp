//! Call-graph cycles and tail cycles (INTERFACE.md section 2, PIPELINE.md "Scheduling"): two
//! pieces of hand-written code that tail-call each other and pass values in `rbx` and `r10` (a
//! custom convention, as the fragments of a split function do), called from a C-callable
//! function that puts its first argument in `rbx`. Built by the host cc from top-level assembly.

use fd_pipeline::{FuncOptions, MemorySink, Options, RunOptions, Schedule, Selector, Session, VerifyOptions};
use fd_x86::regs::{R10, R12, RBX, RCX, RDI, RSI};

const SOURCE: &str = r#"
__asm__(
    ".intel_syntax noprefix\n"
    ".text\n"
    /* frag_a(rbx = value, rcx = count): rbx + count, through frag_b. */
    ".globl frag_a\n"
    ".type frag_a, @function\n"
    "frag_a:\n"
    "    test rcx, rcx\n"
    "    jz 1f\n"
    "    dec rcx\n"
    "    mov r10, rbx\n"
    "    jmp frag_b\n"
    "1:  mov rax, rbx\n"
    "    ret\n"
    ".size frag_a, .-frag_a\n"
    /* frag_b(r10 = value, rcx = count): on to frag_a with value + 1 in rbx. */
    ".globl frag_b\n"
    ".type frag_b, @function\n"
    "frag_b:\n"
    "    lea rbx, [r10 + 1]\n"
    "    jmp frag_a\n"
    ".size frag_b, .-frag_b\n"
    /* long caller(long value, long count) */
    ".globl caller\n"
    ".type caller, @function\n"
    "caller:\n"
    "    push rbx\n"
    "    mov rbx, rdi\n"
    "    mov rcx, rsi\n"
    "    call frag_a\n"
    "    pop rbx\n"
    "    ret\n"
    ".size caller, .-caller\n"
    ".att_syntax prefix\n"
);

long caller(long value, long count);

int main(int argc, char **argv) {
    (void)argv;
    return (int)caller(argc, 3);
}
"#;

fn session(jobs: usize) -> Option<Session> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    let path = fd_testkit::cc::compile_c(SOURCE, &["-O2"]).expect("compile the fixture");
    Some(fd_pipeline::open(&path, &Options { jobs, ..Options::default() }).expect("open"))
}

fn id(session: &Session, name: &str) -> fd_pipeline::FuncId {
    session.select(Selector::Name(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

/// The two fragments are one unit of their component, a tail cycle; the caller comes after it.
#[test]
fn tail_calls_inside_a_component_make_a_unit() {
    let Some(session) = session(2) else { return };
    let schedule = Schedule::all(session.program());
    let (a, b, caller) = (id(&session, "frag_a"), id(&session, "frag_b"), id(&session, "caller"));
    assert_eq!(schedule.component_of(a), schedule.component_of(b));
    let unit = schedule.unit_of(a).expect("scheduled");
    assert_eq!(schedule.unit_of(b), Some(unit));
    assert!(schedule.is_tail_cycle(unit));
    assert_ne!(schedule.component_of(caller), schedule.component_of(a));
    assert!(schedule.unit_of(caller) > Some(unit), "the caller is scheduled after the cycle");
}

/// The fixpoint finds what each fragment reads, the caller is lifted with it (its `rdi` is a
/// parameter: it goes on in `rbx`), every checker passes, and the output does not depend on the
/// number of threads.
#[test]
fn the_summaries_of_a_tail_cycle_are_a_fixpoint() {
    let Some(session) = session(2) else { return };
    let verify = RunOptions {
        func: FuncOptions { verify: Some(VerifyOptions::default()), ..FuncOptions::default() },
        ..RunOptions::default()
    };
    let mut sink = MemorySink::default();
    let stats = session.run(&verify, &mut sink).expect("run");
    assert_eq!(stats.verify_failures(), 0, "{}", stats.table());
    assert_eq!(stats.internal_errors(), 0);
    assert_eq!((stats.fixpoint.cycles, stats.fixpoint.members, stats.fixpoint.unconverged), (1, 2, 0));
    assert_eq!(stats.fixpoint.max_rounds, 3);
    assert_eq!(stats.exits.cycle_tails, 2);

    let mut worker = session.new_worker();
    let mut summary =
        |name| session.decompile_one(id(&session, name), &mut worker, &FuncOptions::default()).summary;
    let a = summary("frag_a");
    assert!(a.reads.contains(RBX) && a.reads.contains(RCX), "{:?}", a.reads);
    assert!(!a.reads.contains(R12), "a register no fragment touches is no read: {:?}", a.reads);
    let b = summary("frag_b");
    assert!(b.reads.contains(R10) && b.reads.contains(RCX), "{:?}", b.reads);
    let caller = summary("caller");
    assert!(caller.reads.contains(RDI) && caller.reads.contains(RSI), "{:?}", caller.reads);

    // One function alone gives the whole run's text (no return demand there).
    let mut plain = MemorySink::default();
    session.run(&RunOptions { no_demand: true, ..RunOptions::default() }, &mut plain).expect("run");
    for (f, text) in plain.texts() {
        assert_eq!(session.decompile_one(f, &mut worker, &FuncOptions::default()).text, text);
    }
    let reference = sink.concatenated();
    for jobs in [1, 6] {
        let Some(other) = self::session(jobs) else { return };
        let mut sink = MemorySink::default();
        other.run(&verify, &mut sink).expect("run");
        assert!(sink.concatenated() == reference, "output with {jobs} threads differs");
    }
}
