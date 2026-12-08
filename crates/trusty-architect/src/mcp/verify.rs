//! The handoff-proof verdict of one `architect_send` (#13006 D2).
//!
//! Why: a send that carries `proof` must record whether the approving
//! binary vouches for it, without this crate reading the Keychain or holding
//! any MAC code (contract: issue comment 7514890265 on #13006).
//! What: [`verdict`] runs `<verifier> handoff verify` once, by absolute path,
//! with the claim as one JSON object on stdin and a 5 s bound; it returns
//! `ok` or `fail:<reason>`. Every error is a `fail:` verdict, never a refusal.
//! Test: the `send_proof_*` tests in `verify_tests.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::process::{Finished, run_bounded_group_input};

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

/// `[a-z_]{1,32}`: the contract's reason pattern.
fn reason_ok(r: &str) -> bool {
    (1..=32).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// Why: the queue line must carry the command's verdict and nothing a
/// broken, slow or lying verifier could turn into `ok`.
/// What: `ok` only for exit 0 with stdout exactly `ok\n` (or `ok`); exit 1
/// or 2 with `fail <reason>` and a reason in the pattern is `fail:<reason>`;
/// a missing or relative verifier, a spawn failure, a timeout, a signal, any
/// other exit code or any other output is [`UNAVAILABLE`].
/// Test: `send_proof_ok_is_recorded`, `send_proof_fail_reason_is_recorded`,
/// `send_proof_missing_binary_fails_closed`, `send_proof_timeout_fails_closed_and_kills_the_child`,
/// `send_proof_unknown_exit_fails_closed`, `send_proof_unparseable_output_fails_closed`,
/// `send_proof_relative_verifier_fails_closed`,
/// `send_proof_descendant_holding_stdout_is_bounded_and_killed`.
pub(crate) fn verdict(verifier: Option<&Path>, c: &Claim<'_>) -> String {
    // #13006: a relative path would resolve against the cwd; refuse it.
    let Some(bin) = verifier.filter(|p| p.is_absolute()) else {
        return UNAVAILABLE.to_owned();
    };
    let input = serde_json::json!({
        "contract": 1,
        "aud": "architect",
        "proof": c.proof,
        "text": c.text,
        "sender": c.sender,
        "kind": c.kind,
        "urgent": u8::from(c.urgent),
    });
    let Ok(bytes) = serde_json::to_vec(&input) else {
        return UNAVAILABLE.to_owned();
    };
    let mut cmd = Command::new(bin);
    cmd.args(["handoff", "verify"]);
    // The child leads its own group, so the 5 s kill reaches a grandchild too;
    // #13006: the group is also killed when the child exits first.
    match run_bounded_group_input(cmd, bytes, VERIFY_TIMEOUT) {
        Ok(f) => read_verdict(&f),
        Err(_) => UNAVAILABLE.to_owned(),
    }
}

/// The verdict a finished run reports; see [`verdict`].
fn read_verdict(f: &Finished) -> String {
    let Ok(out) = std::str::from_utf8(&f.stdout) else {
        return UNAVAILABLE.to_owned();
    };
    let line = out.strip_suffix('\n').unwrap_or(out);
    if line.contains('\n') {
        return UNAVAILABLE.to_owned();
    }
    match (f.status.code(), line.strip_prefix("fail ")) {
        (Some(0), None) if line == "ok" => "ok".to_owned(),
        (Some(1 | 2), Some(r)) if reason_ok(r) => format!("fail:{r}"),
        _ => UNAVAILABLE.to_owned(),
    }
}
