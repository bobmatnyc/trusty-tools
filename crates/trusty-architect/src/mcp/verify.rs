//! The handoff-proof verdict of one `architect_send` (#13006 D2).
//!
//! Why: a send that carries `proof` must record whether the approving
//! binary vouches for it, without this crate reading the Keychain or holding
//! any MAC code (contract: issue comment 7514890265 on #13006).
//! What: [`verdict`] runs `<verifier> handoff verify` once, by absolute path,
//! with the claim as one JSON object on stdin and a 5 s bound; it returns
//! `ok`, `fail:<reason>`, or the [`Cause`] of an unusable run. Every cause is
//! a `fail:` value on the queue, never a refusal; the cause itself goes only
//! to the server's stderr ([`Cause::log_line`]).
//! Test: the `send_proof_*` tests in `verify_tests.rs`.

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::process::{Finished, GroupFailure, RunFailure, run_bounded_group_input};

/// The contract's bound on one verify run; the child is killed after it.
pub(crate) const VERIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// The verdict for a run with no usable answer (contract: "no usable output").
pub(crate) const UNAVAILABLE: &str = "fail:verifier_unavailable";
/// The verdict for a `proof` argument that is not a string.
pub(crate) const MALFORMED: &str = "fail:malformed";

/// `~/.cargo/bin/ta`, from the home directory; `None` when there is no home.
pub fn default_verifier() -> Option<PathBuf> {
    // #13006: an absolute path, never a PATH search.
    std::env::home_dir()
        .filter(|h| h.is_absolute())
        .map(|h| h.join(".cargo/bin/ta"))
}

/// What a send claims, as the verify command reads it.
pub(crate) struct Claim<'a> {
    /// The `proof` argument exactly as received.
    pub(crate) proof: &'a str,
    /// The `text` argument exactly as received.
    pub(crate) text: &'a str,
    /// The `sender` argument.
    pub(crate) sender: &'a str,
    /// The effective sender kind (`fyi` when the argument is absent).
    pub(crate) kind: &'a str,
    /// The `urgent` argument.
    pub(crate) urgent: bool,
}

/// Why: the queue line keeps one value for every unusable run (Architect
/// ruling, 12:41Z on #13006), so the server's own log must say which.
/// What: one fixed cause per unusable outcome; it carries no message text,
/// proof, sender or verifier output, only an exit code or signal number.
/// Test: `send_proof_unknown_exit_fails_closed`, `send_proof_undrained_pipes_are_their_own_cause`,
/// `send_proof_cause_line_carries_no_claim`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause {
    /// No verifier is configured (no home directory).
    NoVerifier,
    /// The verifier path is relative.
    RelativePath,
    /// The claim did not serialize.
    EncodeFailed,
    /// The verifier did not start (missing binary, not executable).
    SpawnFailed,
    /// Waiting on the verifier failed.
    WaitFailed,
    /// The 5 s bound passed.
    Timeout,
    /// The verifier exited, but its pipes were not drained in time.
    Undrained,
    /// The verifier was killed by this signal.
    Signal(i32),
    /// The verifier exited with a code other than 0, 1 or 2.
    ExitCode(i32),
    /// Stdout is not UTF-8.
    StdoutNotUtf8,
    /// Stdout is empty.
    StdoutEmpty,
    /// Stdout has more than one line.
    StdoutMultiline,
    /// Stdout is one line but neither `ok` nor `fail <reason>`.
    StdoutUnparseable,
    /// `fail <reason>` with a reason outside `[a-z_]{1,32}`.
    ReasonPattern,
    /// The exit code and stdout disagree (exit 0 with `fail`, 1 or 2 with `ok`).
    ExitMismatch,
    /// The `proof` argument is not a string; no verifier runs.
    MalformedProof,
}

impl Cause {
    /// The fixed keyword the log line names.
    pub(crate) fn keyword(self) -> &'static str {
        match self {
            Self::NoVerifier => "no_verifier",
            Self::RelativePath => "relative_path",
            Self::EncodeFailed => "encode_failed",
            Self::SpawnFailed => "spawn_failed",
            Self::WaitFailed => "wait_failed",
            Self::Timeout => "timeout",
            Self::Undrained => "pipes_not_drained",
            Self::Signal(_) => "killed_by_signal",
            Self::ExitCode(_) => "unexpected_exit_code",
            Self::StdoutNotUtf8 => "stdout_not_utf8",
            Self::StdoutEmpty => "stdout_empty",
            Self::StdoutMultiline => "stdout_multiline",
            Self::StdoutUnparseable => "stdout_unparseable",
            Self::ReasonPattern => "reason_pattern",
            Self::ExitMismatch => "exit_stdout_mismatch",
            Self::MalformedProof => "proof_not_string",
        }
    }

    /// The queue's `proof` value for this cause: [`MALFORMED`] or [`UNAVAILABLE`].
    pub(crate) fn proof(self) -> &'static str {
        if self == Self::MalformedProof {
            MALFORMED
        } else {
            UNAVAILABLE
        }
    }

    /// Why: the operator needs the cause; the claim must stay out of the log.
    /// What: `architect-mcp: proof verify unusable: cause=<keyword>`, then
    /// `code=` or `signal=` where one applies, `verifier=` (server
    /// configuration, `none` when unset) and `elapsed_ms=`.
    /// Test: `send_proof_cause_line_carries_no_claim`.
    pub(crate) fn log_line(self, verifier: Option<&Path>, elapsed: Duration) -> String {
        let num = match self {
            Self::Signal(n) => format!(" signal={n}"),
            Self::ExitCode(n) => format!(" code={n}"),
            _ => String::new(),
        };
        let path = verifier.map_or_else(|| "none".into(), Path::to_string_lossy);
        format!(
            "architect-mcp: proof verify unusable: cause={}{num} verifier={path} elapsed_ms={}",
            self.keyword(),
            elapsed.as_millis()
        )
    }
}

/// `[a-z_]{1,32}`: the contract's reason pattern.
fn reason_ok(r: &str) -> bool {
    (1..=32).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// Why: the queue line must carry the command's verdict and nothing a
/// broken, slow or lying verifier could turn into `ok`.
/// What: `Ok("ok")` only for exit 0 with stdout exactly `ok\n` (or `ok`);
/// exit 1 or 2 with `fail <reason>` and a reason in the pattern is
/// `Ok("fail:<reason>")`; anything else is `Err(`[`Cause`]`)`, whose
/// [`Cause::proof`] is [`UNAVAILABLE`].
/// Test: `send_proof_ok_is_recorded`, `send_proof_fail_reason_is_recorded`,
/// `send_proof_missing_binary_fails_closed`, `send_proof_timeout_fails_closed_and_kills_the_child`,
/// `send_proof_unknown_exit_fails_closed`, `send_proof_unparseable_output_fails_closed`,
/// `send_proof_relative_verifier_fails_closed`,
/// `send_proof_descendant_holding_stdout_is_bounded_and_killed`,
/// `send_proof_undrained_pipes_are_their_own_cause`.
pub(crate) fn verdict(verifier: Option<&Path>, c: &Claim<'_>) -> Result<String, Cause> {
    let bin = verifier.ok_or(Cause::NoVerifier)?;
    // #13006: a relative path would resolve against the cwd; refuse it.
    if !bin.is_absolute() {
        return Err(Cause::RelativePath);
    }
    let input = serde_json::json!({
        "contract": 1,
        "aud": "architect",
        "proof": c.proof,
        "text": c.text,
        "sender": c.sender,
        "kind": c.kind,
        "urgent": u8::from(c.urgent),
    });
    let bytes = serde_json::to_vec(&input).map_err(|_| Cause::EncodeFailed)?;
    let mut cmd = Command::new(bin);
    cmd.args(["handoff", "verify"]);
    // The child leads its own group, so the 5 s kill reaches a grandchild too;
    // #13006: the group is also killed when the child exits first.
    match run_bounded_group_input(cmd, bytes, VERIFY_TIMEOUT) {
        Ok(f) => read_verdict(&f),
        // #13006: each failure keeps its own cause for the server log.
        Err(GroupFailure::Undrained) => Err(Cause::Undrained),
        Err(GroupFailure::Run(RunFailure::Timeout)) => Err(Cause::Timeout),
        Err(GroupFailure::Run(RunFailure::Spawn(_))) => Err(Cause::SpawnFailed),
        Err(GroupFailure::Run(RunFailure::Wait(_))) => Err(Cause::WaitFailed),
    }
}

/// The verdict a finished run reports; see [`verdict`].
fn read_verdict(f: &Finished) -> Result<String, Cause> {
    // #13006: the checks run in a fixed order so each run gets one cause.
    let out = std::str::from_utf8(&f.stdout).map_err(|_| Cause::StdoutNotUtf8)?;
    let code = match f.status.code() {
        Some(c @ 0..=2) => c,
        Some(c) => return Err(Cause::ExitCode(c)),
        None => return Err(Cause::Signal(f.status.signal().unwrap_or(0))),
    };
    let line = out.strip_suffix('\n').unwrap_or(out);
    if line.is_empty() {
        return Err(Cause::StdoutEmpty);
    }
    if line.contains('\n') {
        return Err(Cause::StdoutMultiline);
    }
    match (code, line.strip_prefix("fail ")) {
        (0, None) if line == "ok" => Ok("ok".to_owned()),
        (1 | 2, Some(r)) if reason_ok(r) => Ok(format!("fail:{r}")),
        (1 | 2, Some(_)) => Err(Cause::ReasonPattern),
        (0, Some(_)) => Err(Cause::ExitMismatch),
        (1 | 2, None) if line == "ok" => Err(Cause::ExitMismatch),
        _ => Err(Cause::StdoutUnparseable),
    }
}
