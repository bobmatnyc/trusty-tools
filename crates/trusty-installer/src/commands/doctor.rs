//! `tctl doctor --self-check <member>` — conformance self-check of a member.
//!
//! Why: The controller-side conformance audit that validates a member speaks the
//! DOC-1 capability-discovery contract: `version --json` returns an envelope with
//! `contract_version` and a non-empty `verbs[]` (DOC-1 D3b / DOC-6 §8).
//!
//! What: #12484 — resolves the member's probe mode from
//! `self_check_probe`: a `contract` member runs `<binary> version --json`
//! through `probe::validate_version_envelope`; a `version-only` member runs
//! `<binary> --version`. Reports the result labelled with its mode (human or
//! `--json`). A member's own `doctor` is run as `<member> doctor`; tctl does
//! not forward it (#12476). This is exclusively the controller's own
//! conformance audit (DOC-5 §1.4).
//!
//! Test: `tests::missing_member_is_usage_error`; the probes and the exit fold
//! are tested in `self_check_probe`, and the CLI path by
//! `self_check_12484::version_only_member_exits_4_not_2`.

use super::self_check_probe::{check_member_at, exit_code, resolve_target, version_only_note};
use crate::output::render_json;

// #12484: the result type moved to `self_check_probe` with the probe table.
pub use super::self_check_probe::SelfCheckResult;

/// Handle `tctl doctor [--self-check <member>]`.
///
/// Why: Phase-2 entry point for the conformance self-check (DOC-6 §8).
/// What: requires `--self-check` AND a member; probes it by its
/// `self_check_probe` mode and renders the result. Exit codes (#12484):
/// `0` the member is a contract member and passed; `4` the member is
/// version-only and answered `--version` (not a full contract pass); `2` any
/// real failure (broken envelope, failed `--version`, missing binary,
/// timeout); `3` usage error (no member). A failure always wins over `4`.
/// Test: `tests::missing_member_is_usage_error`,
/// `self_check_probe::tests::a_failure_wins_over_version_only`.
pub fn run(self_check: bool, member: Option<&str>, json: bool) -> i32 {
    let Some(name) = member else {
        if self_check {
            eprintln!("tctl doctor --self-check: a member name is required");
        } else {
            // #12476: `tctl <member> doctor` forwards nothing; name the binary.
            eprintln!(
                "tctl doctor: use `--self-check <member>` for the controller's \
                 conformance audit, or `<member> doctor` for a member's own doctor"
            );
        }
        return 3;
    };

    // #12484: probe by the member's table mode; never fall back between modes.
    let target = resolve_target(name);
    let path = which::which(&target.binary).ok();
    let results = [check_member_at(&target, path.as_deref())];
    let note = version_only_note(&results);

    if json {
        if render_json(&results[0]).is_err() {
            eprintln!("tctl doctor: failed to write JSON output");
            return 1;
        }
        if let Some(note) = &note {
            eprintln!("{note}");
        }
    } else {
        for r in &results {
            println!(
                "tctl doctor --self-check {} [{}]: {}",
                r.member,
                r.probe_mode.label(),
                r.detail
            );
        }
        if let Some(note) = &note {
            println!("{note}");
        }
    }
    exit_code(&results)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: a missing member must be a clean usage error (exit 3), not a crash.
    /// What: calls `run` with no member; asserts exit 3.
    /// Test: This is the test.
    #[test]
    fn missing_member_is_usage_error() {
        assert_eq!(run(true, None, true), 3);
        assert_eq!(run(false, None, false), 3);
    }
}
