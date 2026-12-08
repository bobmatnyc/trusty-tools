//! The last sync attempt, read from the daily sync log (#12986).
//!
//! Why: the log is free text written by another program; none of it may
//! reach the model. Only an attempt's timestamp (checked digit by digit), an
//! outcome from a closed set and an exit code (a number) leave this module.
//! What: [`last_attempt`] walks the step's shell lines,
//! `[YYYY-MM-DD HH:MM:SS] <message>`, keeping the last `Starting:` attempt
//! and the outcome recorded after it. Every other line is ignored unless it
//! names the step in a form outside the set, which makes the outcome
//! [`Outcome::Unknown`]. A step line with no attempt before it marks the log
//! [`LogScan::Orphan`].
//! Test: `super::tests::an_attempt_with_no_outcome_degrades`,
//! `super::tests::an_unrecognised_step_line_is_unknown_and_degrades`,
//! `super::tests::an_orphan_step_line_degrades_and_hides_older_logs`.

use serde::Serialize;

/// An attempt's outcome. Anything outside `Ok` degrades the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// `OK: <step>` follows the attempt.
    Ok,
    /// `ERROR: <step> failed (exit N)` (or the older `WARNING:` form).
    Failed,
    /// No outcome line follows the attempt: a crashed or killed run.
    NoOutcome,
    /// A line naming the step in no known form, or lines that contradict.
    Unknown,
}

/// The last sync attempt in one log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attempt {
    /// Host-local time, `YYYY-MM-DD HH:MM:SS`, as the log writes it.
    pub started_at_local: String,
    pub outcome: Outcome,
    /// The exit code of a failed attempt.
    pub exit_code: Option<u32>,
}

/// What one daily log says about the step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogScan {
    /// No shell line names the step.
    Silent,
    /// A shell line names the step, but no attempt opens in this log.
    Orphan,
    /// The last attempt in this log.
    Attempt(Attempt),
}

/// What `text` says about `step`: its last attempt, an orphan, or nothing.
///
/// What: `Starting: <step>` opens an attempt; `OK: <step>` and
/// `ERROR:`/`WARNING: <step> failed (exit N)` record its outcome once;
/// `ERROR: failed step: <step>` confirms a failure. A second outcome, a
/// confirmation of no failure, or any other shell line naming the step after
/// the attempt sets [`Outcome::Unknown`]. A step line before the first
/// attempt is not an attempt; with no attempt after it the log is
/// [`LogScan::Orphan`], never [`LogScan::Silent`].
/// Test: `super::tests::an_attempt_with_no_outcome_degrades`,
/// `super::tests::a_failed_attempt_reports_its_exit_code`,
/// `super::tests::an_unrecognised_step_line_is_unknown_and_degrades`,
/// `super::tests::an_orphan_step_line_degrades_and_hides_older_logs`.
pub fn last_attempt(text: &str, step: &str) -> LogScan {
    let mut last: Option<Attempt> = None;
    let mut orphan = false;
    for line in text.lines() {
        let Some((stamp, message)) = shell_line(line) else {
            continue;
        };
        match classify(message.trim_end(), step) {
            Line::Unrelated => {}
            Line::Starting => {
                last = Some(Attempt {
                    started_at_local: stamp.to_string(),
                    outcome: Outcome::NoOutcome,
                    exit_code: None,
                });
            }
            role => match last.as_mut() {
                Some(attempt) => record(attempt, role),
                // #12986: an outcome before any attempt belongs to a run this
                // log does not show; it must not let an older log answer.
                None => orphan = true,
            },
        }
    }
    match last {
        Some(attempt) => LogScan::Attempt(attempt),
        None if orphan => LogScan::Orphan,
        None => LogScan::Silent,
    }
}

/// Apply one outcome line to the open attempt.
fn record(attempt: &mut Attempt, role: Line) {
    attempt.outcome = match (attempt.outcome, role) {
        (Outcome::NoOutcome, Line::Ok) => Outcome::Ok,
        (Outcome::NoOutcome, Line::Failed(code)) => {
            attempt.exit_code = code;
            if code.is_some() {
                Outcome::Failed
            } else {
                Outcome::Unknown
            }
        }
        (Outcome::Failed, Line::FailedStep) => Outcome::Failed,
        _ => Outcome::Unknown,
    };
}

/// One shell line's role for the step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Unrelated,
    Starting,
    Ok,
    /// A failure, with its exit code when the code parses.
    Failed(Option<u32>),
    FailedStep,
    Unrecognised,
}

/// The role of `message` for `step`.
fn classify(message: &str, step: &str) -> Line {
    if !message.contains(step) {
        return Line::Unrelated;
    }
    if message.strip_prefix("Starting: ") == Some(step) {
        return Line::Starting;
    }
    if message.strip_prefix("OK: ") == Some(step) {
        return Line::Ok;
    }
    if message.strip_prefix("ERROR: failed step: ") == Some(step) {
        return Line::FailedStep;
    }
    let failure = message
        .strip_prefix("ERROR: ")
        .or_else(|| message.strip_prefix("WARNING: "))
        .and_then(|rest| rest.strip_prefix(step))
        .and_then(|rest| rest.strip_prefix(" failed (exit "));
    match failure {
        Some(rest) => Line::Failed(exit_code(rest)),
        None => Line::Unrecognised,
    }
}

/// The digits before `)` at the start of `rest`.
fn exit_code(rest: &str) -> Option<u32> {
    let (digits, _) = rest.split_once(')')?;
    if digits.is_empty() || digits.len() > 3 || !all_digits(digits) {
        return None;
    }
    digits.parse().ok()
}

/// True when every byte of `text` is an ASCII digit.
pub fn all_digits(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit())
}

/// `[YYYY-MM-DD HH:MM:SS] <message>` split into stamp and message.
fn shell_line(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('[')?;
    let stamp = rest.get(..19)?;
    let message = rest.get(19..)?.strip_prefix("] ")?;
    is_local_stamp(stamp).then_some((stamp, message))
}

/// True for `YYYY-MM-DD HH:MM:SS`, every digit position a digit.
pub fn is_local_stamp(stamp: &str) -> bool {
    stamp_shape(stamp, b' ')
}

/// True for a 19-byte `YYYY-MM-DD?HH:MM:SS` with `sep` at byte 10.
pub fn stamp_shape(stamp: &str, sep: u8) -> bool {
    let b = stamp.as_bytes();
    if b.len() != 19 {
        return false;
    }
    b.iter().enumerate().all(|(i, &c)| match i {
        4 | 7 => c == b'-',
        10 => c == sep,
        13 | 16 => c == b':',
        _ => c.is_ascii_digit(),
    })
}
