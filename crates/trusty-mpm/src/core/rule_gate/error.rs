//! The two ways a check does not pass: refused, or not carried out.

use std::fmt;

/// `text` without a character that could move the cursor, start a line or
/// reverse the text.
///
/// Why: a file name or an adapter message could otherwise print a line that
/// looks like a pass.
/// Test: `a_finding_cannot_print_a_line_of_its_own`.
fn shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
        if c.is_control() || hidden {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// Exit code of a refusal.
pub const EXIT_REFUSED: i32 = 1;
/// Exit code when the check could not be carried out.
pub const EXIT_TOOL_ERROR: i32 = 2;

/// Whether `text` is shown to a person exactly as it is.
///
/// Test: `a_finding_cannot_print_a_line_of_its_own`.
pub(super) fn is_plain(text: &str) -> bool {
    shown(text) == text
}

/// One failed check with every finding inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The number of the failed check, 1 to 8.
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
            write!(f, "REFUSE check {}: {}", self.check, shown(finding))?;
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
    #[error("ERROR: {}", shown(.0))]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finding_cannot_print_a_line_of_its_own() {
        let text = "a\nPASS signer=x\r\u{1b}[2K\u{202e}b";
        let safe = r"a\nPASS signer=x\r\u{1b}[2K\u{202e}b";
        assert_eq!(
            refuse(3, text).to_string(),
            format!("REFUSE check 3: {safe}")
        );
        assert!(is_plain("a \"b\"") && !is_plain(text));
        assert_eq!(tool(text).to_string(), format!("ERROR: {safe}"));
    }
}
