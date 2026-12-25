//! The two ways a check does not pass: refused, or not carried out.

use std::fmt;

/// Exit code of a refusal.
pub const EXIT_REFUSED: i32 = 1;
/// Exit code when the check could not be carried out.
pub const EXIT_TOOL_ERROR: i32 = 2;

/// One failed check with every finding inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The number of the failed check, 1 to 6.
    pub check: u8,
    /// One sentence per finding.
    pub findings: Vec<String>,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, finding) in self.findings.iter().enumerate() {
            if n > 0 {
                writeln!(f)?;
            }
            write!(f, "REFUSE check {}: {finding}", self.check)?;
        }
        Ok(())
    }
}

/// Why no admission record was written.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GateError {
    /// A check failed: the candidate must not be promoted.
    #[error("{0}")]
    Refused(Refusal),
    /// The check could not be carried out; this is never a pass.
    #[error("ERROR: {0}")]
    Tool(String),
}

impl GateError {
    /// The process exit code of this outcome.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Refused(_) => EXIT_REFUSED,
            Self::Tool(_) => EXIT_TOOL_ERROR,
        }
    }
}

/// A refusal with one finding.
pub(super) fn refuse(check: u8, finding: impl Into<String>) -> GateError {
    refuse_all(check, vec![finding.into()])
}

/// A refusal with several findings of one check.
pub(super) fn refuse_all(check: u8, findings: Vec<String>) -> GateError {
    GateError::Refused(Refusal { check, findings })
}

/// A check that could not be carried out.
pub(super) fn tool(message: impl Into<String>) -> GateError {
    GateError::Tool(message.into())
}
