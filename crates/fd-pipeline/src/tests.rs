//! Tests that need the crate's internals: panic isolation (a panic injected after lifting) and
//! the allocation count of a worker in steady state.

// The only unsafe code: a global allocator that counts the calls of the current thread and
// forwards everything to the system allocator.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use fd_core::Va;

use crate::worker::Work;
use crate::{MemorySink, Options, RunOptions, Session, State};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    // `try_with`: the thread-local may be gone while a thread shuts down.
    let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
}

// SAFETY: every method forwards its arguments unchanged to the system allocator, which upholds
// the `GlobalAlloc` contract; the counter is a const-initialised thread-local `Cell`, which
// does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller's obligations are passed on as they are.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: the caller's obligations are passed on as they are.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The function entry at which the pipeline panics (0: none).
static PANIC_AT: AtomicU64 = AtomicU64::new(0);
/// Held by the tests that run functions on the calling thread, so that none sees another's
/// `PANIC_AT`.
static PANIC_LOCK: Mutex<()> = Mutex::new(());

/// Makes the simplifier's constant memory answer wrong bytes (a deliberate mutation).
static LIE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn maybe_lie(out: &mut [u8]) {
    if LIE.load(Ordering::Relaxed)
        && let Some(byte) = out.first_mut()
    {
        *byte ^= 1;
    }
}

pub(crate) fn maybe_panic(entry: Va) {
    if PANIC_AT.load(Ordering::Relaxed) == entry.0 {
        panic!("injected failure at {entry}");
    }
}

fn fixture_session(jobs: usize) -> Option<Session> {
    if !fd_testkit::cc::cc_available() {
        eprintln!("skipped: no host cc");
        return None;
    }
    let path =
        fd_testkit::cc::compile_c(include_str!("../tests/fixture.c"), &["-O2"]).expect("compile the fixture");
    Some(crate::open(path, &Options { jobs, ..Options::default() }).expect("open the fixture"))
}

#[test]
fn a_panic_is_isolated_and_reported() {
    let Some(session) = fixture_session(2) else { return };
    let victim = session.select(crate::Selector::Name("classify")).expect("classify");
    let entry = session.program().function(victim).entry();
    let _guard = PANIC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PANIC_AT.store(0, Ordering::Relaxed);
        }
    }
    let _reset = Reset;
    PANIC_AT.store(entry.0, Ordering::Relaxed);
    let mut sink = MemorySink::default();
    let stats = session.run(&RunOptions::default(), &mut sink).expect("run");
    assert_eq!(stats.internal_errors(), 1);
    assert_eq!(stats.states[State::Ok as usize], stats.functions - 1);
    let text = sink.texts().find(|&(id, _)| id == victim).map(|(_, t)| t).expect("classify's text");
    assert!(text.contains("state internal-error"), "{text}");
    assert!(text.contains("panic: injected failure at"), "{text}");
    // The others were not affected.
    let main = session.select(crate::Selector::Name("main")).expect("main");
    let main_text = sink.texts().find(|&(id, _)| id == main).map(|(_, t)| t).expect("main's text");
    assert!(main_text.contains("state ok"));
}

#[test]
fn a_worker_allocates_nothing_in_steady_state() {
    let Some(session) = fixture_session(1) else { return };
    let _guard = PANIC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut worker = session.new_worker();
    let view = session.view();
    let data = crate::data::DataCtx { view: &view, statics: session.statics(&view) };
    let work = Work::Full { verify: None, text: Default::default(), demand: Default::default() };
    let pass = |worker: &mut crate::Worker| {
        for f in session.program().functions() {
            let output = worker.run(&session, f.id(), work, None, data, &mut |_| {});
            assert_eq!(output.state, State::Ok);
        }
    };
    pass(&mut worker);
    pass(&mut worker);
    let before = ALLOCATIONS.with(Cell::get);
    pass(&mut worker);
    let allocations = ALLOCATIONS.with(Cell::get) - before;
    // Every stage, the emitter included, reuses its buffers: a pass over functions the worker
    // has seen allocates nothing.
    let functions = session.program().num_functions();
    assert_eq!(allocations, 0, "{allocations} allocations in a steady-state pass over {functions} functions");
}

/// With `FD_CORPUS`: the steady-state allocations of a worker on real binaries (printed; the
/// bound is the one of the old IR printer, one per function).
#[test]
fn a_worker_allocates_little_on_the_corpus() {
    let dir = fd_testkit::skip_without_corpus!();
    let _guard = PANIC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for name in ["bin/sqlite-gcc-O2", "bin/sqlite-pe-O2.exe", "small/m-pe-O2.exe"] {
        let session = crate::open(dir.join(name), &Options { jobs: 1, ..Options::default() }).expect("open");
        let mut worker = session.new_worker();
        let view = session.view();
        let data = crate::data::DataCtx { view: &view, statics: session.statics(&view) };
        let work = Work::Full { verify: None, text: Default::default(), demand: Default::default() };
        let pass = |worker: &mut crate::Worker| {
            for f in session.program().functions() {
                worker.run(&session, f.id(), work, None, data, &mut |_| {});
            }
        };
        pass(&mut worker);
        let before = ALLOCATIONS.with(Cell::get);
        pass(&mut worker);
        let allocations = ALLOCATIONS.with(Cell::get) - before;
        let functions = session.program().num_functions() as u64;
        eprintln!("{name}: {allocations} allocations in a steady-state pass over {functions} functions");
        assert!(allocations <= functions, "{name}: {allocations} allocations for {functions} functions");
    }
}
