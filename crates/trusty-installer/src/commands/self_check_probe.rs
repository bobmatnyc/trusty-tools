//! Per-member probe table for `tctl doctor --self-check` (#12484).
//!
//! Why: the self-check ran `<member> version --json` for every member, but only
//! trusty-analyze and trusty-review answer it with the DOC-1 envelope. Every
//! other stable-set member answers only clap's `--version`, so a healthy
//! install failed the check (#12484). The Architect's ruling ("B, strict form")
//! keeps the strict check for contract members, probes the rest with
//! `--version`, and reports the two kinds apart, with their own exit code.
//!
//! What: [`probe_mode`] is the static table; [`resolve_target`] maps a name to
//! its member, binary and mode; [`check_member_at`] runs that mode's probe and
//! never falls back from one mode to the other; [`exit_code`] folds results to
//! 0 / 4 / 2 and [`version_only_note`] words the exit-4 line.
//!
//! Test: `tests::every_stable_set_member_has_a_probe_mode`,
//! `tests::contract_member_passing_exits_0`,
//! `tests::version_only_member_answering_version_exits_4`,
//! `tests::broken_members_exit_2`, `tests::version_only_timeout_exits_2`,
//! `tests::contract_member_never_falls_back_to_version`,
//! `tests::a_failure_wins_over_version_only`; the CLI path is covered by
//! `self_check_12484::version_only_member_exits_4_not_2`.

use std::path::Path;

use serde::Serialize;

use super::probe::{
    spawn_json_at_path, validate_version_envelope, VersionConformance, VERB_TIMEOUT,
};
use super::runtime::block_on;
use super::stable_set::select_members;

/// How `doctor --self-check` probes one member.
///
/// Why (#12484): the two kinds of member need different probes and must be
/// labelled apart in the output, so a `--version` pass never reads as a full
/// contract pass.
/// What: serialises as `contract` / `version-only`, the same text as
/// [`ProbeMode::label`].
/// Test: `tests::result_json_labels_the_probe_mode`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeMode {
    /// Strict DOC-1 check: `version --json` with `contract_version` + `verbs[]`.
    Contract,
    /// The member has no `version` verb; `--version` must name it and a semver.
    VersionOnly,
}

impl ProbeMode {
    /// The label printed in human output.
    pub fn label(self) -> &'static str {
        match self {
            ProbeMode::Contract => "contract",
            ProbeMode::VersionOnly => "version-only",
        }
    }
}

/// The static probe table, keyed by stable-set crate name.
///
/// Why (#12484): one reviewed place says which members speak the contract.
/// What: `Some(mode)` for every stable-set member, `None` for any other name.
/// A member moves to `Contract` here once it ships `version --json`.
/// Test: `tests::every_stable_set_member_has_a_probe_mode`.
pub fn probe_mode(crate_name: &str) -> Option<ProbeMode> {
    match crate_name {
        "trusty-analyze" | "trusty-review" => Some(ProbeMode::Contract),
        // #13675: trusty-browser answers clap's `--version` only.
        "trusty-search" | "trusty-memory" | "tga" | "trusty-events" | "trusty-console"
        | "trusty-architect" | "trusty-summarizer" | "trusty-browser" | "trusty-mpm"
        | "trusty-installer" => Some(ProbeMode::VersionOnly),
        _ => None,
    }
}

/// One member resolved for the self-check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Stable-set crate name, or the name as given when it is not a member.
    pub member: String,
    /// The binary to spawn.
    pub binary: String,
    /// The probe to run.
    pub mode: ProbeMode,
}

/// Resolve a CLI name (crate name, binary or alias) to a [`Target`].
///
/// Why (#12484): the probed binary is the member's, not the typed name —
/// `trusty-architect` ships `trusty-architect-sched`.
/// What: a stable-set match takes its crate, binary and table mode. A member
/// missing from the table, or a name outside the set, gets the strict
/// `Contract` probe, so a gap in the table can never weaken the check.
/// Test: `tests::resolve_target_uses_the_member_binary`.
pub fn resolve_target(name: &str) -> Target {
    let (selected, _) = select_members(&[name.to_owned()]);
    match selected.into_iter().next() {
        Some(m) => Target {
            mode: probe_mode(&m.crate_name).unwrap_or(ProbeMode::Contract),
            member: m.crate_name,
            binary: m.binary,
        },
        None => Target {
            member: name.to_owned(),
            binary: name.to_owned(),
            mode: ProbeMode::Contract,
        },
    }
}

/// The self-check result for one member.
///
/// Why: a typed result keeps the `--json` output stable and lets the handler
/// render either format from the same data.
/// What: the member, its binary and probe mode, whether the probe answered
/// (`probed`) and passed (`passed`), the DOC-1 breakdown for a contract member,
/// the `--version` text for a version-only member, and a human detail string.
/// Test: `tests::result_json_labels_the_probe_mode`.
#[derive(Clone, Debug, Serialize)]
pub struct SelfCheckResult {
    /// Fixed command tag.
    pub command: &'static str,
    /// Member audited.
    pub member: String,
    /// Binary spawned.
    pub binary: String,
    /// `contract` or `version-only` (#12484).
    pub probe_mode: ProbeMode,
    /// Whether the probe produced an answer to judge.
    pub probed: bool,
    /// Whether the member passed its probe.
    pub passed: bool,
    /// The DOC-1 conformance breakdown (contract members that answered).
    pub conformance: Option<VersionConformance>,
    /// The `--version` output (version-only members that answered).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_output: Option<String>,
    /// Human detail / error message.
    pub detail: String,
}

/// Run `target`'s probe against the binary at `path` (`None` = not installed).
///
/// Why (#12484): taking the resolved path keeps the probe testable with fake
/// binaries and no `PATH` mutation.
/// What: `Contract` runs `version --json` and validates the envelope;
/// `VersionOnly` runs `--version` and requires exit 0 plus the member's crate
/// or binary name and a semver token. A contract member is never retried with
/// `--version`. A missing binary fails in either mode.
/// Test: `tests::contract_member_passing_exits_0`,
/// `tests::version_only_member_answering_version_exits_4`,
/// `tests::broken_members_exit_2`,
/// `tests::contract_member_never_falls_back_to_version`.
pub fn check_member_at(target: &Target, path: Option<&Path>) -> SelfCheckResult {
    let mut r = new_result(target);
    let Some(path) = path else {
        r.detail = format!("{} is not installed (not on PATH)", target.binary);
        return r;
    };
    match target.mode {
        // #12484: no `--version` fallback here — a broken envelope stays a failure.
        ProbeMode::Contract => {
            match block_on(spawn_json_at_path(path, &target.binary, "version")) {
                Ok(v) => {
                    let c = validate_version_envelope(&v);
                    r.probed = true;
                    r.passed = c.conformant;
                    r.detail = if c.conformant {
                        format!("conformant ({} verbs advertised)", c.verb_count)
                    } else {
                        format!(
                            "non-conformant (contract_version:{}, verbs:{})",
                            c.has_contract_version, c.has_verbs
                        )
                    };
                    r.conformance = Some(c);
                }
                Err(e) => r.detail = e.to_string(),
            }
        }
        ProbeMode::VersionOnly => {
            let reply = block_on(spawn_version_at_path(path, &target.binary));
            record_version_reply(&mut r, reply);
        }
    }
    r
}

/// A not-yet-probed, failing result for `target`.
fn new_result(target: &Target) -> SelfCheckResult {
    SelfCheckResult {
        command: "doctor --self-check",
        member: target.member.clone(),
        binary: target.binary.clone(),
        probe_mode: target.mode,
        probed: false,
        passed: false,
        conformance: None,
        version_output: None,
        detail: String::new(),
    }
}

/// Judge a version-only member's `--version` reply into `r`.
///
/// Why (#12484): split from [`check_member_at`] so the timeout arm can be
/// tested on tokio's paused clock, which a nested `block_on` cannot use.
/// What: `Ok` passes iff the text names the member and a semver; `Err`
/// (spawn failure, timeout, non-zero exit) fails with the error as detail.
/// Test: `tests::version_only_timeout_exits_2`.
fn record_version_reply(r: &mut SelfCheckResult, reply: anyhow::Result<String>) {
    match reply {
        Ok(text) => {
            r.probed = true;
            r.passed = names_member_and_semver(&text, &r.member, &r.binary);
            r.detail = if r.passed {
                format!("answers --version ({text}); no `version --json` contract")
            } else {
                format!("`--version` output names neither the member nor a semver: {text:?}")
            };
            r.version_output = Some(text);
        }
        Err(e) => r.detail = e.to_string(),
    }
}

/// Spawn `<path> --version` under [`VERB_TIMEOUT`] and return its trimmed stdout.
///
/// Why (#12484): the version-only probe; the deadline matches
/// `spawn_json_at_path` so a hung member cannot freeze the self-check.
/// What: `Err` on spawn failure, timeout or a non-zero exit.
/// Test: `tests::broken_members_exit_2`, `tests::version_only_timeout_exits_2`.
async fn spawn_version_at_path(path: &Path, label: &str) -> anyhow::Result<String> {
    let out = match tokio::time::timeout(
        VERB_TIMEOUT,
        tokio::process::Command::new(path)
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await
    {
        Err(_) => anyhow::bail!(
            "`{label} --version` did not answer within {}s",
            VERB_TIMEOUT.as_secs()
        ),
        Ok(Err(e)) => anyhow::bail!("failed to spawn `{label} --version`: {e}"),
        Ok(Ok(out)) => out,
    };
    if !out.status.success() {
        anyhow::bail!("`{label} --version` exited with {}", out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Whether `text` has a token equal to `member` or `binary` and a semver token.
fn names_member_and_semver(text: &str, member: &str, binary: &str) -> bool {
    let named = text.split_whitespace().any(|t| t == member || t == binary);
    let semver = text
        .split_whitespace()
        .any(|t| semver::Version::parse(t.trim_start_matches('v')).is_ok());
    named && semver
}

/// Fold results into the self-check exit code (#12484 ruling).
///
/// Why: CI and operators gate on the code, so a `--version` pass must not read
/// as a full contract pass, and a real failure must never be masked by it.
/// What: `2` when any member failed (or nothing was checked); else `4` when
/// any member is version-only; else `0`. Exit `3` stays the CLI usage error.
/// Test: `tests::a_failure_wins_over_version_only`.
pub fn exit_code(results: &[SelfCheckResult]) -> i32 {
    if results.is_empty() || results.iter().any(|r| !r.passed) {
        2
    } else if results
        .iter()
        .any(|r| r.probe_mode == ProbeMode::VersionOnly)
    {
        4
    } else {
        0
    }
}

/// The one-line exit-4 notice, or `None` for any other outcome.
///
/// Why (#12484): the ruling requires the 4 outcome to say which members are
/// version-only and that this is not a full contract pass.
/// What: names the version-only members when [`exit_code`] is 4.
/// Test: `tests::version_only_member_answering_version_exits_4`.
pub fn version_only_note(results: &[SelfCheckResult]) -> Option<String> {
    if exit_code(results) != 4 {
        return None;
    }
    let names: Vec<&str> = results
        .iter()
        .filter(|r| r.probe_mode == ProbeMode::VersionOnly)
        .map(|r| r.member.as_str())
        .collect();
    Some(format!(
        "tctl doctor --self-check: version-only members ({}) answer --version but \
         not `version --json`; this is not a full contract pass (exit 4)",
        names.join(", ")
    ))
}

#[cfg(all(test, unix))]
#[path = "self_check_probe_tests.rs"]
mod tests;
