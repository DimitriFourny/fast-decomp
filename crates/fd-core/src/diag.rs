//! Diagnostics: what a stage could not understand or had to cut short.

use std::borrow::Cow;
use std::fmt;

use crate::Va;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Severity {
    /// Worth knowing, changes nothing about the validity of the output.
    Note,
    /// Something was not understood and is represented as an explicit unknown in the output.
    Warning,
    /// The stage could not produce a result for this item.
    Error,
}

/// What a diagnostic is about. One closed list for the whole pipeline, so that counters can be
/// kept per code; a stage that needs a new code adds it here.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[non_exhaustive]
pub enum DiagCode {
    /// The file or a structure in it ends before its declared size.
    Truncated,
    /// A structure in the file contradicts its format.
    Malformed,
    /// A valid but unsupported file feature, format variant or architecture.
    Unsupported,
    /// Bytes that do not decode to an instruction where code was expected.
    InvalidInstruction,
    /// A decoded instruction without lifted semantics (became an `Unknown` effect).
    UnliftedInstruction,
    /// An indirect jump whose targets were not proven.
    UnresolvedIndirectJump,
    /// A function overlaps another or has no consistent boundary.
    FunctionBoundary,
    /// The code visibly violates a documented premise (ARCHITECTURE.md "Premises").
    PremiseViolated,
    /// The item exceeds a size cut-off and was not processed further.
    SizeCutoff,
    /// A heuristic fact was used (it is marked `likely` in the output).
    Heuristic,
    /// A stack fact could not be proven (an exit's stack pointer, a frame offset); the IR keeps it
    /// explicit.
    UnprovenStack,
    /// A function graph contradicts the code bytes (a block continues after an instruction that
    /// leaves it, a conditional jump inside a block, a block end that does not match its last
    /// instruction): the lifter follows the bytes and ends the block with an unresolved jump.
    GraphMismatch,
    /// The `likely` facts would have left a computation out of a function's text: the decisions
    /// that led to it are taken back.
    LikelyWithdrawn,
    /// A broken internal invariant: a bug in fast-decomp, never an accepted state.
    Internal,
}

impl DiagCode {
    /// Stable lower-case name, used in reports and counters.
    pub const fn name(self) -> &'static str {
        match self {
            DiagCode::Truncated => "truncated",
            DiagCode::Malformed => "malformed",
            DiagCode::Unsupported => "unsupported",
            DiagCode::InvalidInstruction => "invalid-instruction",
            DiagCode::UnliftedInstruction => "unlifted-instruction",
            DiagCode::UnresolvedIndirectJump => "unresolved-indirect-jump",
            DiagCode::FunctionBoundary => "function-boundary",
            DiagCode::PremiseViolated => "premise-violated",
            DiagCode::SizeCutoff => "size-cutoff",
            DiagCode::Heuristic => "heuristic",
            DiagCode::UnprovenStack => "unproven-stack",
            DiagCode::GraphMismatch => "graph-mismatch",
            DiagCode::LikelyWithdrawn => "likely-withdrawn",
            DiagCode::Internal => "internal",
        }
    }
}

/// One diagnostic. The message is optional detail; the code and address identify it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: DiagCode,
    /// The address the diagnostic is about, when there is one.
    pub va: Option<Va>,
    /// Extra detail. `Cow` so that the common fixed messages allocate nothing.
    pub message: Cow<'static, str>,
}

impl Diagnostic {
    pub const fn new(severity: Severity, code: DiagCode, va: Option<Va>) -> Self {
        Diagnostic { severity, code, va, message: Cow::Borrowed("") }
    }

    pub const fn note(code: DiagCode, va: Option<Va>) -> Self {
        Self::new(Severity::Note, code, va)
    }

    pub const fn warning(code: DiagCode, va: Option<Va>) -> Self {
        Self::new(Severity::Warning, code, va)
    }

    pub const fn error(code: DiagCode, va: Option<Va>) -> Self {
        Self::new(Severity::Error, code, va)
    }

    pub fn with_message(mut self, message: impl Into<Cow<'static, str>>) -> Self {
        self.message = message.into();
        self
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Note => "note",
            Severity::Warning => "warning",
            Severity::Error => "error",
        };
        write!(f, "{severity}[{}]", self.code.name())?;
        if let Some(va) = self.va {
            write!(f, " at {va}")?;
        }
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display() {
        let d = Diagnostic::warning(DiagCode::UnliftedInstruction, Some(Va(0x401000)));
        assert_eq!(d.to_string(), "warning[unlifted-instruction] at 0x401000");
        let d = Diagnostic::error(DiagCode::Truncated, None).with_message("section table");
        assert_eq!(d.to_string(), "error[truncated]: section table");
        let d = Diagnostic::note(DiagCode::Heuristic, None).with_message(format!("{} args", 3));
        assert_eq!(d.to_string(), "note[heuristic]: 3 args");
        assert!(Severity::Note < Severity::Warning && Severity::Warning < Severity::Error);
    }
}
