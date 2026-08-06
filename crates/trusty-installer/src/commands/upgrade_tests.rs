//! Unit tests for the `upgrade` module.
//!
//! Why: a sibling file keeps `upgrade.rs` under the 500-SLOC production cap
//! (CLAUDE.md / `scripts/check_line_cap.sh`) — the same split `install.rs` /
//! `install_tests.rs` and `service_bootstrap.rs` / `service_bootstrap_tests.rs`
//! already use.
//!
//! What: the confirm-then-apply decision routing, the JSON report shaping and
//! its exit codes, and the #4964 post-placement decisions — that a daemon is
//! never reinstalled from source after a prebuilt lands, and that a launchd
//! plist pointing at a different file is reported rather than restarted over.
//! The network download, `cargo install`, and `launchctl` paths are
//! side-effecting and are not exercised here.

use super::*;
fn candidate() -> UpdateCandidate {
    UpdateCandidate {
        crate_name: "trusty-search".to_owned(),
        binary: "trusty-search".to_owned(),
        installed: Some("0.19.0".to_owned()),
        latest: "0.20.0".to_owned(),
        daemon: true,
        is_install: false,
    }
}

/// Build an `UpgradeOutcome` with the pre-#3554 default shadow state
/// (clear — `shadow_ok: true`, empty detail), so tests that only care
/// about the binary-upgrade dimension don't have to repeat those fields.
fn outcome(member: &str, ok: bool, detail: &str) -> UpgradeOutcome {
    UpgradeOutcome {
        member: member.to_owned(),
        ok,
        detail: detail.to_owned(),
        shadow_ok: true,
        shadow_detail: String::new(),
    }
}

/// Why: The non-applying envelope is a public contract; pin its shape.
/// What: Builds a needs-confirmation report; asserts keys.
/// Test: This is the test.
#[test]
fn report_serialises() {
    let report = UpgradeReport::non_applying("needs_confirmation", vec![candidate()]);
    let v = serde_json::to_value(&report).expect("serialises");
    assert_eq!(v["command"], "upgrade");
    assert_eq!(v["status"], "needs_confirmation");
    assert_eq!(v["candidates"][0]["crate_name"], "trusty-search");
    assert_eq!(v["members"].as_array().expect("array").len(), 0);
}

/// Why: An applied report's `all_ok` must reflect member outcomes.
/// What: Mixes ok + failed; asserts all_ok false and status "applied".
/// Test: This is the test.
#[test]
fn applied_report_all_ok() {
    let report = UpgradeReport::applied(
        vec![candidate()],
        vec![outcome("a", true, ""), outcome("b", false, "boom")],
    );
    assert!(!report.all_ok);
    assert_eq!(report.status, "applied");
}

/// Why: #3554 review (HIGH) — a just-upgraded binary that is provably
/// PATH-shadowed by a stale copy is a genuine "looks upgraded, actually
/// not live" failure; the report must not claim `all_ok: true` in that
/// case, mirroring `install::tests::report_all_ok_reflects_shadow_failure`.
/// What: one member with `ok: true, shadow_ok: false` → `all_ok == false`
/// and exit code 2; a `shadow_ok: true` (clear) member → `all_ok == true`.
/// Test: this is the test.
#[test]
fn applied_report_all_ok_reflects_shadow_failure() {
    let shadowed = UpgradeReport::applied(
        vec![candidate()],
        vec![UpgradeOutcome {
            member: "trusty-mpm".to_owned(),
            ok: true,
            detail: "upgraded to 0.19.29".to_owned(),
            shadow_ok: false,
            shadow_detail: "PATH SHADOWED: installed trusty-mpm 0.19.29 to \
                            /x/.local/bin/tm, but the shell resolves `tm` to \
                            /x/.cargo/bin/tm (0.19.26)"
                .to_owned(),
        }],
    );
    assert!(
        !shadowed.all_ok,
        "a genuine PATH-shadow condition must flip all_ok to false"
    );
    assert_eq!(shadowed.exit_code(), 2);

    let clear = UpgradeReport::applied(
        vec![candidate()],
        vec![outcome("trusty-mpm", true, "upgraded to 0.19.29")],
    );
    assert!(
        clear.all_ok,
        "a clear (non-shadowed) upgrade must not flip all_ok"
    );
    assert_eq!(clear.exit_code(), 0);
}

/// Why: Exit codes are the automation contract; pin each status mapping.
/// What: Asserts the four status → exit-code mappings.
/// Test: This is the test.
#[test]
fn exit_codes_per_status() {
    assert_eq!(
        UpgradeReport::non_applying("nothing_to_do", vec![]).exit_code(),
        0
    );
    assert_eq!(
        UpgradeReport::non_applying("needs_confirmation", vec![candidate()]).exit_code(),
        3
    );
    assert_eq!(
        UpgradeReport::non_applying("declined", vec![candidate()]).exit_code(),
        4
    );
    let applied_ok = UpgradeReport::applied(vec![candidate()], vec![outcome("a", true, "")]);
    assert_eq!(applied_ok.exit_code(), 0);
}

/// Why: The load-bearing safety invariant from re-review: the `tty` value
/// that gates the interactive prompt MUST be the same value fed to
/// `decide_apply` as `is_tty`. A divergence would let a user answer "yes"
/// while the gate silently treats the session as non-interactive (or the
/// reverse). This pins the single-source-of-truth `tty` binding.
/// What: For every (has_candidates, yes, tty, json) combination, asserts
/// (a) `build_apply_inputs.is_tty` equals the probed `tty`, and (b) whenever
/// `should_prompt` is true the same `tty` was true — so the consent path and
/// the gate's TTY view are always consistent.
/// Test: This is the test.
#[test]
fn prompt_gate_matches_apply_inputs() {
    for &has_candidates in &[true, false] {
        for &yes in &[true, false] {
            for &tty in &[true, false] {
                for &json in &[true, false] {
                    let prompt = should_prompt(has_candidates, yes, tty, json);
                    // The consent the prompt would yield is irrelevant to
                    // the invariant; what matters is the TTY value is shared.
                    let inputs = build_apply_inputs(has_candidates, yes, tty, prompt);
                    // (a) the gate sees exactly the probed tty.
                    assert_eq!(inputs.is_tty, tty);
                    // (b) we only ever prompt when that same tty is true.
                    if prompt {
                        assert!(tty, "prompted without a TTY the gate also sees");
                    }
                }
            }
        }
    }
}

/// Why: An unknown member must fail fast at selection (exit 3) and never
/// reach the network/apply path — a pure, offline-safe guard test.
/// What: Calls `run` with a bogus member in `--json` mode; asserts exit 3.
/// Test: This is the test.
#[test]
fn run_unknown_member_is_error() {
    let code = run(false, false, false, true, &["not-a-tool".to_owned()], true);
    assert_eq!(code, 3);
}

/// Why (#4964): the defect this pins is the prebuilt-success daemon branch
/// calling `upgrade_and_restart`, whose FIRST act is `cargo install
/// <crate> --locked` — a from-source rebuild into a different directory,
/// spawned unconditionally, so a host with no Rust toolchain failed the
/// upgrade after the binary had already landed. `upgrade_one` itself cannot
/// be unit-tested (it needs a live GitHub Releases download and a live
/// launchd), so the decision is named as data and asserted here; reverting
/// the call site to `if c.daemon { upgrade_and_restart(…) }` orphans
/// `post_prebuilt_action`, and `-D warnings` fails the build on the dead
/// code. The two together are what a revert has to get past.
/// What: a daemon maps to `ActivateDaemon` — health-gate the placed file
/// and make launchd run it, never reinstall it — and a non-daemon to
/// `ShadowCheck`.
/// Test: This is the test.
#[test]
fn post_prebuilt_action_never_reinstalls_a_daemon() {
    assert_eq!(
        post_prebuilt_action(true),
        PostPrebuiltAction::ActivateDaemon,
        "the binary is already on disk; a daemon must never trigger cargo install"
    );
    assert_eq!(post_prebuilt_action(false), PostPrebuiltAction::ShadowCheck);
}

/// Why (#4964 review): `launchctl bootstrap` loads the plist FILE and never
/// re-renders it, and `lifecycle::launchd_control` builds a label-only
/// config whose `exe_path` is an inert placeholder. So on a host where
/// `tctl install` took its cargo fallback, `ProgramArguments[0]` is
/// `$CARGO_HOME/bin/<binary>` while the prebuilt upgrade just wrote
/// `~/.local/bin/<binary>` — restarting there relaunches the OLD binary,
/// and reporting "restarted" asserts something untrue. Comparing before
/// restarting is the whole guard.
/// What: no program path is `Unverifiable` (nothing contradicts a restart);
/// the same file — including a symlinked spelling of it — is `Matches`; a
/// different file is `Elsewhere`, carrying the path to name in the report.
/// Test: This is the test.
#[test]
fn classify_plist_target_maps_the_three_states() {
    let placed = std::path::Path::new("/home/x/.local/bin/trusty-search");
    assert_eq!(
        classify_plist_target(None, placed),
        PlistTarget::Unverifiable
    );
    assert_eq!(
        classify_plist_target(Some("/home/x/.local/bin/trusty-search"), placed),
        PlistTarget::Matches
    );
    assert_eq!(
        classify_plist_target(Some("/home/x/.cargo/bin/trusty-search"), placed),
        PlistTarget::Elsewhere(std::path::PathBuf::from("/home/x/.cargo/bin/trusty-search")),
        "a plist pointing at the other install directory must be reported, not restarted"
    );

    // A symlinked spelling of the SAME file must not read as a mismatch.
    let dir = tempfile::Builder::new()
        .prefix("tctl-plist-4964-")
        .tempdir()
        .expect("tempdir");
    let real = dir.path().join("trusty-search");
    std::fs::write(&real, b"binary").expect("write");
    let link = dir.path().join("trusty-search-link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    assert_eq!(
        classify_plist_target(link.to_str(), &real),
        PlistTarget::Matches,
        "two spellings of one file are not a mismatch"
    );
}

/// Why (#4964 review): when the plist points elsewhere the upgrade must not
/// report a restart it did not perform. The condition is the same class the
/// `shadow_ok` field already carries — the binary that was upgraded is not
/// the binary that will run — so it flows through `all_ok` to exit code 2
/// and to the human summary instead of a silent success.
/// What: `shadow_ok` is false and the message names both the placed path
/// and the path the plist starts.
/// Test: This is the test.
#[test]
fn plist_mismatch_detail_flips_shadow_ok_and_names_both_paths() {
    let d = UpgradeDetail::plist_elsewhere(
        "upgraded to 0.42.4".to_owned(),
        std::path::Path::new("/home/x/.local/bin/trusty-search"),
        std::path::Path::new("/home/x/.cargo/bin/trusty-search"),
    );
    assert!(!d.shadow_ok, "a plist pointing elsewhere is not a success");
    assert!(d.shadow_detail.contains("/home/x/.local/bin/trusty-search"));
    assert!(d.shadow_detail.contains("/home/x/.cargo/bin/trusty-search"));

    let report = UpgradeReport::applied(
        vec![candidate()],
        vec![UpgradeOutcome {
            member: "trusty-search".to_owned(),
            ok: true,
            detail: d.detail,
            shadow_ok: d.shadow_ok,
            shadow_detail: d.shadow_detail,
        }],
    );
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
}

/// Why: `--check` must be read-only (delegates to `updates`) and never reach
/// the apply path. This performs a live crates.io probe, so it is
/// `#[ignore]`-tagged to keep CI fast and offline-deterministic.
/// What: Calls `run` with `check = true`; asserts exit 0 (read-only).
/// Test: `cargo test -p trusty-installer -- --include-ignored`.
#[test]
#[ignore = "performs a live crates.io probe; run with --include-ignored"]
fn run_check_is_readonly() {
    let code = run(true, false, false, false, &["tga".to_owned()], true);
    assert_eq!(code, 0);
}
