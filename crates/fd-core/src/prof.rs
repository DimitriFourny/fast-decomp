//! Opt-in phase timers: where the thread time goes inside each stage (`fast-decomp bench
//! --profile`, docs/internals/PERF.md).
//!
//! A phase is a `static` [`Phase`]; `let _t = fd_core::phase!("opt.ssa");` times the rest of the
//! scope. Disabled (the default), a timer costs one relaxed atomic load. Enabled, each thread keeps
//! its own table (no contention between threads) and a stack of the open phases, so that every
//! phase gets its inclusive time and its *self* time (inclusive minus the phases opened inside
//! it). [`report`] sums the tables of every thread that ever timed something.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static ENABLED: AtomicBool = AtomicBool::new(false);
/// The names of the phases registered so far; a phase's id is its index plus one.
static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
/// Every thread's table.
static TABLES: Mutex<Vec<Arc<Mutex<Table>>>> = Mutex::new(Vec::new());

/// Turns the timers on or off for the whole process.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// A named phase. Create it with [`phase!`](crate::phase).
pub struct Phase {
    name: &'static str,
    id: AtomicU32,
}

impl Phase {
    pub const fn new(name: &'static str) -> Phase {
        Phase { name, id: AtomicU32::new(0) }
    }

    /// Starts timing; the phase ends when the returned timer is dropped.
    #[inline]
    pub fn start(&'static self) -> Timer {
        if !ENABLED.load(Ordering::Relaxed) {
            return Timer { open: None };
        }
        self.start_enabled()
    }

    #[cold]
    fn start_enabled(&'static self) -> Timer {
        let id = match self.id.load(Ordering::Acquire) {
            0 => self.register(),
            id => id,
        };
        LOCAL.with(|local| local.borrow_mut().open.push(Duration::ZERO));
        Timer { open: Some((id, Instant::now())) }
    }

    fn register(&'static self) -> u32 {
        // Two threads may both get here: `id_of` gives them the same id.
        let id = id_of(self.name);
        self.id.store(id, Ordering::Release);
        id
    }
}

/// The id of the phase called `name` (phases of the same name share an id).
fn id_of(name: &'static str) -> u32 {
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let index = match names.iter().position(|&n| n == name) {
        Some(index) => index,
        None => {
            names.push(name);
            names.len() - 1
        }
    };
    index as u32 + 1
}

/// Records a phase timed by the caller (it counts as closed inside the current open phase).
pub fn add(name: &'static str, elapsed: Duration) {
    if enabled() {
        record(id_of(name), elapsed, false);
    }
}

/// An open phase (see [`Phase::start`]).
#[must_use = "the phase ends when the timer is dropped"]
pub struct Timer {
    open: Option<(u32, Instant)>,
}

impl Drop for Timer {
    #[inline]
    fn drop(&mut self) {
        if let Some((id, start)) = self.open {
            record(id, start.elapsed(), true);
        }
    }
}

#[cold]
fn record(id: u32, elapsed: Duration, opened: bool) {
    LOCAL.with(|local| {
        let mut local = local.borrow_mut();
        let children = if opened { local.open.pop().unwrap_or_default() } else { Duration::ZERO };
        if let Some(parent) = local.open.last_mut() {
            *parent += elapsed;
        }
        let mut table = local.table.lock().unwrap_or_else(|e| e.into_inner());
        let index = id as usize - 1;
        if table.len() <= index {
            table.resize(index + 1, Entry::default());
        }
        let entry = &mut table[index];
        entry.total += elapsed;
        entry.own += elapsed.saturating_sub(children);
        entry.count += 1;
    });
}

#[derive(Clone, Copy, Default)]
struct Entry {
    total: Duration,
    own: Duration,
    count: u64,
}

type Table = Vec<Entry>;

struct Local {
    /// Per open phase, the time of the phases closed inside it.
    open: Vec<Duration>,
    table: Arc<Mutex<Table>>,
}

thread_local! {
    static LOCAL: RefCell<Local> = RefCell::new({
        let table = Arc::new(Mutex::new(Table::new()));
        TABLES.lock().unwrap_or_else(|e| e.into_inner()).push(table.clone());
        Local { open: Vec::new(), table }
    });
}

/// One phase, summed over every thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PhaseTime {
    pub name: &'static str,
    /// Thread time from start to end, phases inside included.
    pub total: Duration,
    /// Thread time not spent in another phase opened inside this one.
    pub own: Duration,
    /// How many times the phase ran.
    pub count: u64,
}

/// Every phase that ran since the last [`reset`], in registration order.
pub fn report() -> Vec<PhaseTime> {
    let names = NAMES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut out: Vec<PhaseTime> = names
        .iter()
        .map(|&name| PhaseTime { name, total: Duration::ZERO, own: Duration::ZERO, count: 0 })
        .collect();
    for table in TABLES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let table = table.lock().unwrap_or_else(|e| e.into_inner());
        for (sum, entry) in out.iter_mut().zip(table.iter()) {
            sum.total += entry.total;
            sum.own += entry.own;
            sum.count += entry.count;
        }
    }
    out.retain(|p| p.count > 0);
    out
}

/// Clears every thread's table (phases stay registered).
pub fn reset() {
    for table in TABLES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        table.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// `let _t = phase!("name");` times the rest of the enclosing scope as phase `name` (see the
/// [module documentation](crate::prof)).
#[macro_export]
macro_rules! phase {
    ($name:literal) => {{
        static PHASE: $crate::prof::Phase = $crate::prof::Phase::new($name);
        PHASE.start()
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_phases_split_inclusive_and_own_time() {
        set_enabled(true);
        {
            let _outer = crate::phase!("test.outer");
            std::thread::sleep(Duration::from_millis(2));
            for _ in 0..2 {
                let _inner = crate::phase!("test.inner");
                std::thread::sleep(Duration::from_millis(3));
            }
        }
        set_enabled(false);
        {
            // Disabled: nothing is recorded.
            let _ignored = crate::phase!("test.disabled");
        }
        let report = report();
        let get = |name| report.iter().find(|p| p.name == name).copied();
        let outer = get("test.outer").expect("outer recorded");
        let inner = get("test.inner").expect("inner recorded");
        assert_eq!((outer.count, inner.count), (1, 2));
        assert!(inner.total >= Duration::from_millis(6));
        assert_eq!(inner.own, inner.total);
        assert_eq!(outer.own, outer.total - inner.total);
        assert!(get("test.disabled").is_none());
    }
}
