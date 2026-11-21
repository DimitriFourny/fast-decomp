//! The x86-64 lifter of fast-decomp: the register model, the two calling conventions, and
//! `lift`, which turns a `FuncGraph` and its code bytes into register-form IR.
//! See `docs/X86.md`.

mod abi;
mod cx;
mod flags;
pub mod intrinsics;
mod lift;
pub mod regs;
mod sem_int;
mod sem_str;
mod sem_vec;

pub use abi::{SYSV, WIN64, call_sets};
/// The mnemonics [`LiftScratch::unlifted`] counts by.
pub use iced_x86::Mnemonic;
pub use lift::{
    CallResolver, CallSpec, CodeSlice, CodeSource, LiftOptions, LiftScratch, LiftStats,
    interface_return_reads, lift, lift_with,
};
pub use regs::ISA;
