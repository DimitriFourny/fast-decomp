//! Native execution of single machine instructions.
//!
//! [`NativeRunner`] runs one instruction on the real CPU, in a child process, from a
//! caller-supplied [`CpuState`] and [`Memory`], and reports the state and memory afterwards. It is
//! the ground truth of validity check V1 (lifter + IR interpreter versus the CPU).
//!
//! Supported on x86-64 Linux. Elsewhere [`NativeRunner::new`] returns [`Error::Unsupported`], so
//! tests skip (see [`skip_without_native!`](crate::skip_without_native)).

use std::fmt;

use crate::mem::{MapError, MemChange, Memory};
use crate::state::CpuState;

// The one place in the crate that needs `unsafe`: ptrace, fork and raw memory mappings.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[allow(unsafe_code)]
mod linux;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use linux as imp;

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod unsupported;
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
use unsupported as imp;

/// The signal a faulting instruction raised.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Signal {
    /// #PF (with a fault address) or #GP / #SS (without).
    Segv,
    Bus,
    /// #DE (integer divide error) or an unmasked SIMD / x87 floating-point exception.
    Fpe,
    /// #UD.
    Ill,
    /// `int3` (and `int1`): a trap that is not the harness's own single-step trap.
    Trap,
    /// A system call attempt, blocked by the child's seccomp filter.
    Sys,
    Other(i32),
}

/// Why an instruction did not complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub signal: Signal,
    /// The kernel's `si_code` (e.g. `SEGV_MAPERR` = 1, `SEGV_ACCERR` = 2, `FPE_INTDIV` = 1).
    pub code: i32,
    /// The inaccessible address, for page faults. `None` for faults that carry no address
    /// (general protection: non-canonical address, misaligned `movaps`, privileged instruction).
    pub addr: Option<u64>,
}

/// The result of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The instruction completed (for [`NativeRunner::run`] on a `rep` instruction: one iteration
    /// did). `mem` lists the bytes of writable regions that changed, in address order.
    Stepped { state: CpuState, mem: Vec<MemChange> },
    /// The instruction raised a fault. `state` is the state at the fault: x86 faults are precise,
    /// so it is the initial state except for iterations a `rep` instruction completed earlier.
    Fault { fault: Fault, state: CpuState, mem: Vec<MemChange> },
    /// [`NativeRunner::run_until_rip_leaves`] only: RIP was still at the instruction after the
    /// allowed number of steps.
    StepLimit { state: CpuState, mem: Vec<MemChange> },
}

impl Outcome {
    /// The CPU state at the end of the run, whatever the outcome.
    pub fn state(&self) -> &CpuState {
        match self {
            Outcome::Stepped { state, .. }
            | Outcome::Fault { state, .. }
            | Outcome::StepLimit { state, .. } => state,
        }
    }

    /// The changed bytes, whatever the outcome.
    pub fn mem(&self) -> &[MemChange] {
        match self {
            Outcome::Stepped { mem, .. } | Outcome::Fault { mem, .. } | Outcome::StepLimit { mem, .. } => mem,
        }
    }

    pub fn fault(&self) -> Option<Fault> {
        match self {
            Outcome::Fault { fault, .. } => Some(*fault),
            _ => None,
        }
    }

    pub fn is_stepped(&self) -> bool {
        matches!(self, Outcome::Stepped { .. })
    }
}

/// A failure of the harness itself (never the result of the instruction under test).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not an x86-64 Linux host.
    Unsupported,
    /// The child process could not be created or prepared.
    Spawn(String),
    /// A region could not be mapped in the child.
    Map {
        addr: u64,
        errno: i32,
    },
    /// The regions exceed the runner's arena.
    TooMuchMemory {
        requested: u64,
        limit: u64,
    },
    /// The state cannot be installed (reserved MXCSR bits, segment base out of range).
    BadState(String),
    /// The child did not stop within the time limit; it was killed.
    Timeout,
    /// The child died or stopped in a way the harness does not understand; it was killed.
    ChildLost(String),
    /// A system call of the harness failed.
    Os {
        what: &'static str,
        errno: i32,
    },
    Region(MapError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => f.write_str("native execution needs an x86-64 Linux host"),
            Error::Spawn(why) => write!(f, "cannot start the execution child: {why}"),
            Error::Map { addr, errno } => {
                write!(f, "cannot map region at {addr:#x} in the child (errno {errno})")
            }
            Error::TooMuchMemory { requested, limit } => {
                write!(f, "regions total {requested:#x} bytes, the limit is {limit:#x}")
            }
            Error::BadState(why) => write!(f, "state cannot be installed: {why}"),
            Error::Timeout => f.write_str("the execution child did not stop in time and was killed"),
            Error::ChildLost(why) => write!(f, "the execution child was lost: {why}"),
            Error::Os { what, errno } => write!(f, "{what} failed (errno {errno})"),
            Error::Region(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<MapError> for Error {
    fn from(e: MapError) -> Self {
        Error::Region(e)
    }
}

/// Executes single instructions on the host CPU. See the module documentation and
/// `docs/TESTKIT.md`.
///
/// A runner owns one long-lived child process and must stay on the thread that created it (the
/// kernel ties a ptrace tracee to the tracing thread), hence it is not `Send`. Create one per
/// test; creation costs about a millisecond.
pub struct NativeRunner {
    inner: imp::Runner,
}

impl NativeRunner {
    /// Starts the execution child.
    pub fn new() -> Result<Self, Error> {
        Ok(Self { inner: imp::Runner::new()? })
    }

    /// Whether this host can execute natively at all.
    pub fn supported() -> bool {
        cfg!(all(target_os = "linux", target_arch = "x86_64"))
    }

    /// Installs `state` and `mem` and executes exactly one single-step at `state.rip`: one
    /// instruction, or one iteration of a `rep`-prefixed string instruction.
    pub fn run(&mut self, state: &CpuState, mem: &Memory) -> Result<Outcome, Error> {
        self.inner.run(state, mem, 1, false).map(|(outcome, _)| outcome)
    }

    /// Like [`run`](Self::run), but keeps single-stepping while RIP still equals `state.rip`, so a
    /// `rep` instruction runs to completion. Gives up with [`Outcome::StepLimit`] after
    /// `max_steps` steps. Also returns the number of steps taken.
    pub fn run_until_rip_leaves(
        &mut self,
        state: &CpuState,
        mem: &Memory,
        max_steps: u32,
    ) -> Result<(Outcome, u32), Error> {
        self.inner.run(state, mem, max_steps.max(1), true)
    }

    /// Kills the child; the next run starts a fresh one. Results must not depend on this.
    pub fn respawn(&mut self) {
        self.inner.kill_child();
    }

    /// How many children this runner has started so far.
    pub fn spawn_count(&self) -> u32 {
        self.inner.spawn_count()
    }

    /// The child's `/proc/<pid>/maps`, for inspecting what generated code can reach.
    pub fn child_maps(&mut self) -> Result<String, Error> {
        self.inner.child_maps()
    }
}

impl fmt::Debug for NativeRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeRunner").field("spawn_count", &self.spawn_count()).finish_non_exhaustive()
    }
}

/// Evaluates to a [`NativeRunner`], or prints a notice and returns from the calling test when the
/// host cannot execute natively.
#[macro_export]
macro_rules! skip_without_native {
    () => {
        match $crate::native::NativeRunner::new() {
            Ok(runner) => runner,
            Err($crate::native::Error::Unsupported) => {
                eprintln!("skipped: native execution needs an x86-64 Linux host");
                return;
            }
            Err(e) => panic!("native runner: {e}"),
        }
    };
}
