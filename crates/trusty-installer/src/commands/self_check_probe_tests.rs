//! Tests for `self_check_probe` (#12484), driven by fake member binaries.

use std::path::{Path, PathBuf};

use super::*;
use crate::commands::stable_set::stable_set;

/// A fake member: `version --json` and `--version` each answer as given.
///
/// `json` / `version` are shell snippets run for that argv; anything else
/// exits 2 like clap's "unrecognized subcommand".
fn fake(dir: &Path, name: &str, json: &str, version: &str) -> PathBuf {
    let path = dir.join(name);
    let body = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = version ] && [ \"$2\" = --json ]; then {json}; fi\n\
         if [ \"$1\" = --version ]; then {version}; fi\n\
         echo \"error: unrecognized subcommand '$1'\" >&2; exit 2\n"
    );
    crate::commands::test_support::write_exec_script(&path, &body);
    path
}

const ENVELOPE: &str = r#"echo '{"contract_version":1,"verbs":["version"]}'; exit 0"#;
const NO_JSON: &str = "echo 'error: unrecognized subcommand' >&2; exit 2";

fn target(member: &str, mode: ProbeMode) -> Target {
    Target {
        member: member.to_owned(),
        binary: member.to_owned(),
        mode,
    }
}

/// Why (#12484): a member added to `stable_set()` without a probe mode would
/// silently get the strict check and fail a healthy install again.
/// What: every stable-set crate has a table entry.
/// Test: This is the test.
#[test]
fn every_stable_set_member_has_a_probe_mode() {
    let missing: Vec<String> = stable_set()
        .into_iter()
        .filter(|m| probe_mode(&m.crate_name).is_none())
        .map(|m| m.crate_name)
        .collect();
    assert!(
        missing.is_empty(),
        "members with no probe mode: {missing:?}"
    );
    assert_eq!(probe_mode("trusty-analyze"), Some(ProbeMode::Contract));
    assert_eq!(probe_mode("trusty-mpm"), Some(ProbeMode::VersionOnly));
    assert_eq!(probe_mode("not-a-member"), None);
}

/// Why: the probed binary is the member's, and an unknown name stays strict.
/// What: `trusty-architect` resolves to its sched binary; a stranger is Contract.
/// Test: This is the test.
#[test]
fn resolve_target_uses_the_member_binary() {
    let t = resolve_target("trusty-architect");
    assert_eq!(t.binary, "trusty-architect-sched");
    assert_eq!(t.mode, ProbeMode::VersionOnly);
    assert_eq!(
        resolve_target("trusty-architect-sched").member,
        "trusty-architect"
    );
    assert_eq!(resolve_target("not-a-member").mode, ProbeMode::Contract);
}

/// Why: exit 0 is reserved for an all-contract, all-pass check.
/// What: a contract fake with a valid envelope passes and exits 0.
/// Test: This is the test.
#[test]
fn contract_member_passing_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = fake(dir.path(), "trusty-analyze", ENVELOPE, NO_JSON);
    let r = check_member_at(&target("trusty-analyze", ProbeMode::Contract), Some(&bin));
    assert!(r.passed, "{}", r.detail);
    assert_eq!(exit_code(std::slice::from_ref(&r)), 0);
    assert_eq!(version_only_note(&[r]), None);
}

/// Why (#12484): a version-only member answering `--version` is exit 4, and the
/// notice names it and says this is not a full contract pass.
/// What: a fake with only `--version` passes, exits 4, and gets the note.
/// Test: This is the test.
#[test]
fn version_only_member_answering_version_exits_4() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = fake(
        dir.path(),
        "trusty-mpm",
        NO_JSON,
        "echo 'trusty-mpm 1.15.1'; exit 0",
    );
    let r = check_member_at(&target("trusty-mpm", ProbeMode::VersionOnly), Some(&bin));
    assert!(r.passed, "{}", r.detail);
    assert_eq!(r.version_output.as_deref(), Some("trusty-mpm 1.15.1"));
    assert_eq!(exit_code(std::slice::from_ref(&r)), 4);
    let note = version_only_note(&[r]).expect("exit 4 has a note");
    assert!(note.contains("trusty-mpm") && note.contains("not a full contract pass"));
}

/// Why: every real failure is exit 2 — a broken envelope, a failing or
/// unrecognisable `--version`, or a missing binary.
/// What: each case fails its probe and folds to exit 2.
/// Test: This is the test.
#[test]
fn broken_members_exit_2() {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    let cases = [
        (
            target("trusty-review", ProbeMode::Contract),
            Some(fake(
                d,
                "trusty-review",
                r#"echo '{"contract_version":1}'; exit 0"#,
                NO_JSON,
            )),
        ),
        (
            target("trusty-search", ProbeMode::VersionOnly),
            Some(fake(d, "trusty-search", NO_JSON, "exit 1")),
        ),
        (
            target("trusty-memory", ProbeMode::VersionOnly),
            Some(fake(
                d,
                "trusty-memory",
                NO_JSON,
                "echo 'something 1.0.0'; exit 0",
            )),
        ),
        (
            target("trusty-console", ProbeMode::VersionOnly),
            Some(fake(
                d,
                "trusty-console",
                NO_JSON,
                "echo 'trusty-console dev'; exit 0",
            )),
        ),
        (target("trusty-events", ProbeMode::VersionOnly), None),
        (target("trusty-analyze", ProbeMode::Contract), None),
    ];
    for (t, bin) in cases {
        let r = check_member_at(&t, bin.as_deref());
        assert!(!r.passed, "{} must fail: {}", t.member, r.detail);
        assert_eq!(exit_code(&[r]), 2, "{}", t.member);
    }
}

/// Why (#12484 ruling point 5): a contract member whose `version --json` is
/// broken must fail even when its `--version` would pass.
/// What: the fake answers `--version` well and `version --json` not at all.
/// Test: This is the test.
#[test]
fn contract_member_never_falls_back_to_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = fake(
        dir.path(),
        "trusty-analyze",
        NO_JSON,
        "echo 'trusty-analyze 0.13.1'; exit 0",
    );
    let r = check_member_at(&target("trusty-analyze", ProbeMode::Contract), Some(&bin));
    assert!(!r.passed);
    assert_eq!(r.version_output, None);
    assert_eq!(exit_code(&[r]), 2);
}

/// Why: a failure must always win over the exit-4 outcome.
/// What: a passing version-only result plus a failed one folds to 2.
/// Test: This is the test.
#[test]
fn a_failure_wins_over_version_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let good = fake(
        dir.path(),
        "trusty-mpm",
        NO_JSON,
        "echo 'trusty-mpm 1.15.1'; exit 0",
    );
    let ok = check_member_at(&target("trusty-mpm", ProbeMode::VersionOnly), Some(&good));
    let bad = check_member_at(&target("trusty-analyze", ProbeMode::Contract), None);
    assert_eq!(exit_code(&[ok.clone(), bad]), 2);
    assert_eq!(exit_code(&[ok]), 4);
    assert_eq!(exit_code(&[]), 2);
}

/// Why (#12484 ruling point 4): `--json` labels each member's probe mode.
/// What: the serialised result carries `probe_mode` as the label text.
/// Test: This is the test.
#[test]
fn result_json_labels_the_probe_mode() {
    let r = check_member_at(&target("trusty-mpm", ProbeMode::VersionOnly), None);
    let v = serde_json::to_value(&r).expect("serialises");
    assert_eq!(v["probe_mode"], "version-only");
    assert_eq!(v["command"], "doctor --self-check");
    let c = check_member_at(&target("trusty-review", ProbeMode::Contract), None);
    let v = serde_json::to_value(&c).expect("serialises");
    assert_eq!(v["probe_mode"], ProbeMode::Contract.label());
}

/// Why (#12484): a version-only member that hangs on `--version` is a real
/// failure (exit 2), not a pass and not a frozen self-check.
/// What: on tokio's paused clock, a fake that sleeps on `--version` hits the
/// deadline; the recorded result fails and folds to exit 2.
/// Test: This is the test.
#[tokio::test(start_paused = true)]
async fn version_only_timeout_exits_2() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = fake(dir.path(), "trusty-mpm", NO_JSON, "sleep 300");
    let t = target("trusty-mpm", ProbeMode::VersionOnly);
    let started = tokio::time::Instant::now();
    let reply = spawn_version_at_path(&bin, &t.binary).await;
    assert!(
        started.elapsed() >= VERB_TIMEOUT,
        "the deadline must expire"
    );
    let mut r = new_result(&t);
    record_version_reply(&mut r, reply);
    assert!(r.detail.contains("did not answer"), "{}", r.detail);
    assert!(!r.passed);
    assert_eq!(exit_code(&[r]), 2);
}
