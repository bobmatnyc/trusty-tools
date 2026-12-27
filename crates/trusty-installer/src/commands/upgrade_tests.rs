//! Tests for `upgrade.rs`.
//!
//! Why a sibling file: `upgrade.rs` is production source under the 500-SLOC cap
//! and #4964 pushed it over. Moving the test bodies to a `_tests.rs` sibling
//! (3000-SLOC test cap) is the split `service_bootstrap.rs` /
//! `service_bootstrap_tests.rs` already uses here.
//!
//! What: the report shaping and exit codes, the TTY/consent invariant, and the
//! #4964 Phase 1 restart-plan and no-`upgrade_and_restart` guards.

use super::upgrade_finish::{evict_result, restart_plan, upgrade_summary, RestartPlan};
use super::upgrade_member::upgrade_via_cargo;
use super::upgrade_verify::{placed_state_error, verify_applied};
use super::*;
use crate::commands::deployment_record::DeploymentAudit;
#[cfg(unix)]
use crate::download::{
    test_fixture::{
        dir_snapshot, fake_cargo_install, lagging_cargo_install, place_installer, InstallerFixture,
    },
    version_guard::DowngradeRefusal,
};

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
        service_ok: true,
        service_detail: String::new(),
        installed: None,
        applied: None,
        size_bytes: 0,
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
            service_ok: true,
            service_detail: String::new(),
            installed: Some("0.19.26".to_owned()),
            applied: Some("0.19.29".to_owned()),
            size_bytes: 0,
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

/// Why (#12474): a failed lookup read as "up to date", and applying only the
/// members that answered would move part of the set silently.
/// What: a partial outcome (one candidate, one failure) plans no apply: the
/// report is `could_not_check`, exits 1, lists both, says nothing was applied
/// and never says "up to date". A clean outcome passes its candidates through.
/// Test: This is the test.
#[test]
fn a_failed_lookup_applies_nothing_and_exits_one() {
    let failure = LookupFailure {
        crate_name: "trusty-memory".to_owned(),
        reason: "connection refused".to_owned(),
    };
    let report = UpgradeReport::plan(CheckOutcome {
        candidates: vec![candidate()],
        failures: vec![failure],
        skipped: vec![],
    })
    .expect_err("a failed lookup must not plan an apply");
    assert_eq!(report.status, "could_not_check");
    assert_eq!(report.exit_code(), 1);
    assert!(report.members.is_empty());
    let text = render_could_not_check(&report);
    assert!(text.contains("trusty-search 0.19.0 → 0.20.0"), "{text}");
    assert!(text.contains("could not check 1 tool(s)"), "{text}");
    assert!(text.contains("trusty-memory: connection refused"), "{text}");
    assert!(text.contains("Nothing was applied"), "{text}");
    assert!(!text.contains("up to date"), "{text}");
    let json = serde_json::to_value(&report).expect("serialises");
    assert_eq!(json["failures"][0]["crate_name"], "trusty-memory");

    let clean = UpgradeReport::plan(CheckOutcome {
        candidates: vec![candidate()],
        failures: vec![],
        skipped: vec![],
    })
    .expect("every lookup answered");
    assert_eq!(clean, vec![candidate()]);
}

/// The stable-set member crates.io has no release of today (#12846).
const UNPUBLISHED: &str = "trusty-summarizer";

/// Whether `tctl upgrade` asks crates.io about a member: it is not internal.
/// Destructured, not `m.<field>`, so the public-leak scan's hostname pattern
/// does not read the field access as a host name (#12846).
fn looked_up(
    &crate::commands::stable_set::StableMember { internal, .. }: &crate::commands::stable_set::StableMember,
) -> bool {
    !internal
}

/// `check_candidates_with` over the full stable set against a stubbed
/// registry: every member reads as installed at 1.0.0, and `answer` stands in
/// for crates.io (`Ok(None)` is its typed 404).
async fn check_with_stub_registry(
    answer: impl Fn(&str) -> anyhow::Result<Option<String>>,
) -> CheckOutcome {
    let set = crate::commands::stable_set::stable_set();
    assert!(
        set.iter()
            .any(|m| m.crate_name == UNPUBLISHED && looked_up(m)),
        "{UNPUBLISHED} must be a looked-up stable-set member for these tests"
    );
    crate::commands::update_engine::check_candidates_with(
        &set,
        |_| Some("1.0.0".to_owned()),
        |name| {
            let answered = answer(&name);
            async move { answered }
        },
    )
    .await
}

/// A registry with no release of `UNPUBLISHED` and 99.0.0 of every other crate.
fn registry_without_unpublished(name: &str) -> anyhow::Result<Option<String>> {
    Ok((name != UNPUBLISHED).then(|| "99.0.0".to_owned()))
}

/// Why (#12846): one member with no crates.io release (a 404) stopped every
/// upgrade with `could_not_check`.
/// What: a stubbed registry answers 404 for trusty-summarizer and a newer
/// version for every other member; the plan offers every other looked-up
/// member, in order, and not trusty-summarizer.
/// Test: This is the test.
#[tokio::test]
async fn a_crates_io_404_skips_the_member_and_upgrades_the_rest_12846() {
    let checked = check_with_stub_registry(registry_without_unpublished).await;
    let expected: Vec<String> = crate::commands::stable_set::stable_set()
        .into_iter()
        .filter(|m| looked_up(m) && m.crate_name != UNPUBLISHED)
        .map(|m| m.crate_name)
        .collect();
    let candidates =
        UpgradeReport::plan(checked).expect("a crates.io 404 alone must not stop the run");
    let offered: Vec<String> = candidates.into_iter().map(|c| c.crate_name).collect();
    assert!(!offered.is_empty());
    assert_eq!(offered, expected);
}

/// Why (#12846): an upgrade with a skipped member must warn and must not
/// exit 0, and the skip must not mask a worse exit code.
/// What: from the stubbed registry, the skip carries trusty-summarizer and the
/// reason; an all-ok apply exits `EXIT_SKIPPED_UNPUBLISHED` (5) with one
/// warning line and a JSON `skipped` entry; "nothing to do" with a skip also
/// exits 5; a failed member keeps exit 2; no skip keeps exit 0.
/// Test: This is the test.
#[tokio::test]
async fn an_upgrade_with_a_skip_warns_once_and_exits_five_12846() {
    use crate::commands::update_engine::UNPUBLISHED_REASON;
    let checked = check_with_stub_registry(registry_without_unpublished).await;
    assert!(checked.failures.is_empty(), "{checked:?}");
    let skipped = checked.skipped.clone();
    let names: Vec<&str> = skipped.iter().map(|s| s.crate_name.as_str()).collect();
    assert_eq!(names, [UNPUBLISHED]);
    assert_eq!(skipped[0].reason, UNPUBLISHED_REASON);

    let candidates = UpgradeReport::plan(checked).expect("a 404 alone plans an apply");
    let members: Vec<UpgradeOutcome> = candidates
        .iter()
        .map(|c| outcome(&c.crate_name, true, ""))
        .collect();
    let report = UpgradeReport::applied(candidates, members).with_skipped(skipped.clone());
    assert!(report.all_ok);
    // #12846: the code is pinned by value, not only by name.
    assert_eq!(report.exit_code(), 5);
    assert_eq!(report.exit_code(), EXIT_SKIPPED_UNPUBLISHED);
    let warning = super::super::updates::render_skips(&report.skipped);
    assert_eq!(
        warning,
        format!("warning: skipped {UNPUBLISHED}: {UNPUBLISHED_REASON}\n")
    );
    let json = serde_json::to_value(&report).expect("serialises");
    assert_eq!(json["status"], "applied");
    assert_eq!(json["skipped"][0]["crate_name"], UNPUBLISHED);

    let idle = UpgradeReport::non_applying("nothing_to_do", vec![]).with_skipped(skipped.clone());
    assert_eq!(idle.exit_code(), EXIT_SKIPPED_UNPUBLISHED);
    let failed = UpgradeReport::applied(vec![candidate()], vec![outcome("a", false, "boom")])
        .with_skipped(skipped);
    assert_eq!(failed.exit_code(), 2);
    let clean = UpgradeReport::applied(vec![candidate()], vec![outcome("a", true, "")]);
    assert_eq!(clean.exit_code(), 0);
}

/// Why (#12846 fail-open check): only a typed 404 is a skip; every other
/// lookup failure must still stop the run as #12474 made it.
/// What: per failure kind (network, timeout, HTTP 5xx, body parse, an
/// unparseable version), with trusty-summarizer also answering 404 and every
/// other member newer: the plan is `could_not_check`, exits 1, applies
/// nothing, and names the failing member with its reason.
/// Test: This is the test.
#[tokio::test]
async fn a_non_404_lookup_failure_still_aborts_with_exit_one_12846() {
    let failing = "trusty-search";
    let cases: [(Result<&str, &str>, &str); 5] = [
        (Err("connection refused"), "connection refused"),
        (Err("operation timed out"), "operation timed out"),
        (
            Err("HTTP status server error (503 Service Unavailable)"),
            "503 Service Unavailable",
        ),
        (Err("parsing crates.io: expected value"), "expected value"),
        (Ok("not-a-version"), "cannot compare"),
    ];
    for (answer, reason) in cases {
        let checked = check_with_stub_registry(|name| {
            if name == failing {
                answer
                    .map(|v| Some(v.to_owned()))
                    .map_err(|e| anyhow::anyhow!("{e}"))
            } else {
                registry_without_unpublished(name)
            }
        })
        .await;
        let report = UpgradeReport::plan(checked).expect_err("a non-404 failure must stop the run");
        assert_eq!(report.status, "could_not_check", "{reason}");
        assert_eq!(report.exit_code(), 1, "{reason}");
        assert!(report.members.is_empty(), "{reason}");
        assert!(
            report
                .failures
                .iter()
                .any(|f| f.crate_name == failing && f.reason.contains(reason)),
            "{reason}: {:?}",
            report.failures
        );
        let text = render_could_not_check(&report);
        assert!(text.contains("Nothing was applied"), "{text}");
    }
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

// ── #4964 Phase 1: the restart happens, and it is the only thing that
//    happens on the prebuilt branch ────────────────────────────────────
//
// These do NOT invoke the restart — `restart_member` bounces real daemons.
// They pin the decision, which is where the defect lived: every daemon
// member's "restart" resolved to `std::process::exit(1)` in a process
// launchd does not supervise, so nothing was ever bounced.

/// Why: the load-bearing Phase 1a assertion. Every daemon member must
/// PLAN a restart. Before the fix all of them planned one in name only.
/// What: on macOS, the three launchd daemons plan `Launchd` and trusty-mpm
/// plans `OwnVerb` — matching what `tctl restart` does for the same
/// members, which is the point of sharing the implementation.
///
/// #6290, #6350: trusty-review and trusty-analyze both left the launchd loop.
/// Neither has a unit to bounce, and asserting one for analyze is what pinned
/// the defect `upgrade_evicts_a_retired_members_unit` now pins the fix for.
/// Test: this is the test.
#[test]
fn restart_plan_daemons_restart() {
    use super::super::stable_set::ManageStrategy;
    for binary in ["trusty-search", "trusty-memory", "trusty-console"] {
        assert_eq!(
            restart_plan(binary, true, true),
            RestartPlan::Restart(ManageStrategy::Launchd),
            "{binary} must be bounced through launchd after an upgrade"
        );
    }
    // #6290, #6350: upgrading a retired member has nothing to bounce — the
    // next invocation IS the new binary. It is not a no-op either: the stale
    // unit is EVICTED here. This assertion previously expected `NoRestart` for
    // review, which is what let the upgrade path leave that unit loaded (#6290
    // review, HIGH), and `Restart(Launchd)` for analyze, which would have
    // bootstrapped the very unit #6350 evicts.
    for retired in ["trusty-review", "trusty-analyze"] {
        assert_eq!(
            restart_plan(retired, true, true),
            RestartPlan::EvictRetired,
            "{retired} has no process to restart, but its retired unit must \
             still be cleared"
        );
        assert!(
            !matches!(restart_plan(retired, true, true), RestartPlan::Restart(_)),
            "and nothing may be bounced for {retired}"
        );
    }
    assert_eq!(
        restart_plan("trusty-mpm", true, true),
        RestartPlan::Restart(ManageStrategy::OwnVerb),
        "trusty-mpm is process-managed, not launchd"
    );
    // Process-managed members restart on any platform.
    assert_eq!(
        restart_plan("trusty-mpm", true, false),
        RestartPlan::Restart(ManageStrategy::OwnVerb)
    );
}

/// REGRESSION (#6350): `tctl upgrade` evicts trusty-analyze's retired unit.
///
/// Why: analyze carries `daemon: true`, so before its row joined
/// `RETIRED_SERVICES` it fell through to `ManageStrategy::Launchd` and
/// `restart_plan` returned `Restart(Launchd)` — sending `restart_member` at the
/// retired `com.trusty.analyze` label and bootstrapping the unit the
/// retirement exists to remove. The port guard could not catch it: analyze has
/// bound no port since #6287, so `resolve_guard_ports` is empty and
/// `guard_bootstrap_label` permits vacuously.
///
/// What: drives `restart_plan` — the upgrade path's own decision function, not
/// `bootstrap_one` — and asserts analyze routes to the SAME eviction review
/// does, on both platforms. One mechanism, two rows.
/// Test: this is the test.
#[test]
fn upgrade_evicts_the_retired_analyze_unit() {
    use crate::commands::stable_set::{manage_strategy_for, ManageStrategy};
    assert_eq!(
        manage_strategy_for("trusty-analyze", true),
        ManageStrategy::None,
        "a retired member has no lifecycle to control — that part is correct"
    );

    for macos in [true, false] {
        assert_eq!(
            restart_plan("trusty-analyze", true, macos),
            RestartPlan::EvictRetired,
            "a retired member must be EVICTED by the upgrade, not bounced \
             through launchd (macos={macos})"
        );
    }
}

/// Why: `tga` is the one non-daemon in the stable set; bouncing it would be
/// meaningless and `restart_member` would try to `launchctl bootout` a
/// label that does not exist.
/// What: a non-daemon plans no restart.
/// Test: this is the test.
#[test]
fn restart_plan_non_daemon_is_a_noop() {
    assert!(matches!(
        restart_plan("tga", false, true),
        RestartPlan::NoRestart(_)
    ));
}

/// Why: launchd is macOS-only. A Linux host has no supervisor to bounce, so
/// the upgrade must report the binary landed and say what is left to do —
/// not fail because `launchd_control` bails on the platform.
/// What: a launchd member off macOS plans no restart, with a note naming
/// the binary.
/// Test: this is the test.
#[test]
fn restart_plan_launchd_member_off_macos_is_manual() {
    match restart_plan("trusty-search", true, false) {
        RestartPlan::NoRestart(note) => {
            assert!(note.contains("trusty-search"), "{note}");
            assert!(note.contains("manually"), "{note}");
        }
        other => panic!("expected a manual-restart note off macOS, got {other:?}"),
    }
}

/// Why (#4964 Phase 1b): the double-write. `upgrade_and_restart` runs
/// `cargo install <crate> --locked` unconditionally, so calling it from the
/// prebuilt branch — where the binary is already on disk — wrote the same
/// binary to two directories in one command, and errored out on a machine
/// with no Rust toolchain AFTER the new binary had landed. Six of the seven
/// stable-set members are daemons, so it fired on nearly every upgrade.
///
/// Asserting the outcome of that call is not possible offline (it needs a
/// real registry and a real daemon), so this pins the mechanism instead: no
/// call site in this crate. It goes red the moment the call is
/// reintroduced anywhere under `src/`, which is the exact regression.
///
/// What: walks every `.rs` file under this crate's `src/` and asserts no
/// non-comment line contains the CALL form — the path-qualified
/// `…update::upgrade_and_restart(`. Matching the call form rather than the
/// bare identifier is what lets this file keep naming the symbol in prose
/// (and in this assertion) without matching itself; the cost is that a
/// re-export imported under a different name would slip past, which is not
/// the shape that went wrong here.
/// Test: this is the test.
#[test]
fn no_installer_call_site_invokes_upgrade_and_restart() {
    // Assembled at runtime so this line does not match its own needle.
    let call = format!("update::{}(", "upgrade_and_restart");
    let call = call.as_str();
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders: Vec<String> = Vec::new();
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("src must be readable") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("source must be readable");
            for (n, line) in text.lines().enumerate() {
                let t = line.trim_start();
                if t.starts_with("//") || t.starts_with('*') {
                    continue;
                }
                if line.contains(call) {
                    offenders.push(format!("{}:{}", path.display(), n + 1));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "tctl must not call `upgrade_and_restart`: it runs `cargo install` even when \
         the prebuilt already landed (the #4964 double-write), and its restart is \
         `std::process::exit(1)`, which restarts nothing when the caller is a terminal \
         process launchd does not supervise. Restart via `lifecycle::restart_member` \
         instead.\nfound: {offenders:#?}"
    );
}

/// REGRESSION (#6290): `tctl upgrade` evicts a retired member's unit.
///
/// Why: `restart_plan` read `manage_strategy_for("trusty-review", true)`, which
/// is `ManageStrategy::None` for a retired member, and returned
/// `NoRestart("no restart needed (not a daemon)")` — the member reported ok with
/// `com.trusty.review` still loaded. KeepAlive::Always then respawned `serve` on
/// the throttle interval forever, and only `tctl install` cleared it, which an
/// operator has no reason to run after an upgrade.
/// What: drives `restart_plan` — the upgrade path's own decision function, not
/// `bootstrap_one` — and asserts it routes to the eviction on both platforms.
#[test]
fn upgrade_evicts_a_retired_members_unit() {
    use crate::commands::stable_set::{manage_strategy_for, ManageStrategy};
    assert_eq!(
        manage_strategy_for("trusty-review", true),
        ManageStrategy::None,
        "a retired member has no lifecycle to control — that part is correct"
    );

    for macos in [true, false] {
        assert_eq!(
            restart_plan("trusty-review", true, macos),
            RestartPlan::EvictRetired,
            "a retired member must be EVICTED by the upgrade, not skipped as a \
             non-daemon (macos={macos})"
        );
    }
}

/// REGRESSION (#6290): a retired unit that will not go down fails the member's
/// upgrade rather than being reported as a note.
#[test]
fn evict_result_failure_fails_the_upgrade() {
    use crate::commands::service_bootstrap::BootstrapAction;
    let err = evict_result(
        BootstrapAction::Failed("com.trusty.review: still loaded".to_owned()),
        "trusty-review",
    )
    .expect_err("a unit that will not go down must fail the upgrade");
    assert!(
        err.to_string().contains("still loaded"),
        "the operator needs the reason: {err}"
    );
}

/// A clean eviction is a note on a successful upgrade, not a failure.
#[test]
fn evict_result_success_is_a_note() {
    use crate::commands::service_bootstrap::BootstrapAction;
    let note = evict_result(
        BootstrapAction::Skipped("trusty-review has no launchd service".to_owned()),
        "trusty-review",
    )
    .expect("an absent unit must not fail the upgrade");
    assert!(!note.is_empty());
}

/// A tga candidate at `installed`, with crates.io reporting `latest`.
fn tga_candidate(installed: &str, latest: &str) -> UpdateCandidate {
    UpdateCandidate {
        crate_name: "tga".to_owned(),
        binary: "tga".to_owned(),
        installed: Some(installed.to_owned()),
        latest: latest.to_owned(),
        daemon: false,
        is_install: false,
    }
}

/// Why (#8642 Fail-Open Check): a placed prebuilt whose `--version` is not the
/// tag it was downloaded as is not the release the operator was promised.
/// What: tag 10.0.0, binary reports 8.0.0 → `Err` naming both versions.
/// Test: This is the test.
#[test]
fn verify_applied_rejects_a_version_that_does_not_match_the_tag() {
    let c = tga_candidate("8.0.0", "10.0.0");
    let err = verify_applied(&c, Some("10.0.0"), "tga 8.0.0").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("8.0.0") && msg.contains("10.0.0"), "{msg}");
}

/// Why (#8642 Fail-Open Check): the reported defect — tga 8.0.0 placed over
/// 8.0.0 was reported upgraded. A non-advancing result must be an error that
/// reaches `ok: false` and a non-zero exit, on either install branch.
/// What: installed 8.0.0; tag 8.0.0 (prebuilt) and no tag (cargo) both `Err`;
/// the resulting failed outcome makes the applied report exit 2.
/// Test: This is the test.
#[test]
fn verify_applied_rejects_a_non_advancing_upgrade() {
    let c = tga_candidate("8.0.0", "10.0.0");
    let prebuilt = verify_applied(&c, Some("8.0.0"), "tga 8.0.0").unwrap_err();
    assert!(
        prebuilt.to_string().contains("did not advance"),
        "{prebuilt}"
    );
    let cargo = verify_applied(&c, None, "tga 7.9.0").unwrap_err();
    assert!(cargo.to_string().contains("installed 8.0.0"), "{cargo}");

    let report =
        UpgradeReport::applied(vec![c], vec![outcome("tga", false, &prebuilt.to_string())]);
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
}

/// Why (#8642): prebuilts lag crates.io (#6164). A release newer than
/// installed but older than latest is a real upgrade, not a failure.
/// What: installed 8.0.0, latest 10.0.0, binary reports 9.0.1 → `Ok("9.0.1")`;
/// a fresh install (no installed version) accepts any version.
/// Test: This is the test.
#[test]
fn verify_applied_accepts_an_advance_that_lags_latest() {
    let c = tga_candidate("8.0.0", "10.0.0");
    assert_eq!(
        verify_applied(&c, Some("9.0.1"), "tga 9.0.1").unwrap(),
        "9.0.1"
    );
    let fresh = UpdateCandidate {
        installed: None,
        ..tga_candidate("0.0.0", "10.0.0")
    };
    assert_eq!(
        verify_applied(&fresh, None, "tga 10.0.0").unwrap(),
        "10.0.0"
    );
}

/// Why (#8642): the detail must name both the applied version and crates.io's
/// latest when the prebuilt lags it.
/// What: lagging → both numbers; at latest → no latest suffix.
/// Test: This is the test.
#[test]
fn upgrade_summary_names_installed_applied_and_latest() {
    let c = tga_candidate("8.0.0", "10.0.0");
    assert_eq!(
        upgrade_summary(&c, "9.0.1"),
        "upgraded 8.0.0 → 9.0.1 (crates.io latest 10.0.0)"
    );
    assert_eq!(upgrade_summary(&c, "10.0.0"), "upgraded 8.0.0 → 10.0.0");
}

/// Why (#8642): the human summary printed `0.00 MiB` and no versions.
/// What: a member with versions and a 2 MiB binary renders all three.
/// Test: This is the test.
#[test]
fn member_line_shows_versions_and_size() {
    let m = UpgradeOutcome {
        installed: Some("8.0.0".to_owned()),
        applied: Some("10.0.0".to_owned()),
        size_bytes: 2 * 1024 * 1024,
        ..outcome("tga", true, "")
    };
    assert_eq!(member_line(&m), "tga: 8.0.0 → 10.0.0 (2.00 MiB)");
}

/// Why (#8642 review): the binary is replaced before verification, so a
/// failed check must say what is on disk now, not imply nothing changed.
/// What: a tag mismatch (tag 10.0.0, binary reports 8.0.0) wrapped by
/// `placed_state_error` names the verification failure, the replaced path,
/// and the version it now holds.
/// Test: This is the test.
#[test]
fn placed_state_error_names_the_replaced_path_and_version() {
    let c = tga_candidate("8.0.0", "10.0.0");
    let path = std::path::Path::new("/x/.cargo/bin/tga");
    let err = verify_applied(&c, Some("10.0.0"), "tga 8.0.0").unwrap_err();
    let msg = placed_state_error(err, path, "tga 8.0.0").to_string();
    assert!(msg.contains("release tag is 10.0.0"), "{msg}");
    assert!(
        msg.contains("/x/.cargo/bin/tga was already replaced and now holds 8.0.0"),
        "{msg}"
    );
    assert!(msg.contains("previous binary was not kept"), "{msg}");
}

/// #9396: an upgrade that placed trusty-mpm runs the just-placed `tm content
/// update`, by its concrete path, after every member's upgrade.
#[test]
fn upgrade_of_trusty_mpm_runs_content_update() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::succeeding();
    let outcomes = vec![
        outcome("trusty-search", true, "upgraded"),
        outcome("trusty-mpm", true, "upgraded"),
    ];
    let report = applied_with_content(
        vec![candidate()],
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        &no_audit,
    );
    assert_eq!(
        runner.calls(),
        vec![(
            dir.path().join("tm"),
            vec!["content".to_owned(), "update".to_owned()]
        )]
    );
    assert!(report.content.as_ref().is_some_and(|c| c.ok), "{report:?}");
    assert_eq!(report.exit_code(), 0);

    // An upgrade that did not place trusty-mpm runs nothing.
    let quiet = FakeRunner::succeeding();
    let placed = vec![("trusty-search".to_owned(), dir.path().join("trusty-search"))];
    let report = applied_with_content(
        vec![candidate()],
        vec![outcome("trusty-search", true, "upgraded")],
        &placed,
        &quiet,
        true,
        &no_audit,
    );
    assert!(quiet.calls().is_empty());
    assert!(report.content.is_none());
}

/// #9396 Fail-Open Check: a failed content step after an upgrade exits
/// non-zero and names `tm content update`; every member's upgrade stands.
#[test]
fn a_failed_content_update_after_an_upgrade_exits_non_zero() {
    use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::failing();
    let outcomes = vec![
        outcome("trusty-search", true, "upgraded"),
        outcome("trusty-mpm", true, "upgraded"),
    ];
    let report = applied_with_content(
        vec![candidate()],
        outcomes,
        &placed_with_mpm(dir.path()),
        &runner,
        true,
        &no_audit,
    );
    assert!(report.members.iter().all(|m| m.ok), "{report:?}");
    let content = report.content.as_ref().expect("the content step ran");
    assert!(!content.ok);
    assert!(content.detail.contains("tm content update"), "{content:?}");
    assert!(!report.all_ok);
    assert_eq!(report.exit_code(), 2);
}

/// #10588 Fail-Open Check: an upgrade whose trusty-review is newer than the
/// content `tm content update` pinned exits non-zero, naming the file.
#[test]
fn upgrade_fails_when_content_is_older_than_a_placed_binary() {
    use crate::commands::content_step::tests::{
        placed_with_mpm_and_review, FakeRunner, PRINCIPLES,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::review_newer_than_content();
    let outcomes = vec![
        outcome("trusty-mpm", true, "upgraded"),
        outcome("trusty-review", true, "upgraded"),
    ];
    let report = applied_with_content(
        vec![candidate()],
        outcomes,
        &placed_with_mpm_and_review(dir.path()),
        &runner,
        true,
        &no_audit,
    );
    assert_eq!(runner.calls().len(), 2, "update, then the check");
    assert!(report.members.iter().all(|m| m.ok), "{report:?}");
    let content = report.content.as_ref().expect("the content step ran");
    assert!(!content.ok);
    assert!(content.detail.contains(PRINCIPLES), "{content:?}");
    assert_eq!(report.exit_code(), 2);
}

/// Why: #10607 — the same gate as install's, on the upgrade path.
/// What: a drift finding turns an all-ok applied report into exit 2.
/// Test: This is the test.
#[test]
fn a_deployment_drift_after_an_upgrade_exits_non_zero() {
    use crate::commands::deployment_record::{DeploymentAudit, DriftFinding, DriftKind};
    let audit = DeploymentAudit {
        state: "drifted",
        findings: vec![DriftFinding {
            member: "trusty-search".to_owned(),
            kind: DriftKind::RunningVersion,
            detail: String::new(),
        }],
    };
    let report = || UpgradeReport::applied(Vec::new(), vec![outcome("trusty-search", true, "ok")]);
    assert_eq!(report().exit_code(), 0);
    assert_eq!(report().with_deployment(Some(audit)).exit_code(), 2);
    assert_eq!(report().with_deployment(None).exit_code(), 0);
}

/// Why: #10607 — the record holds the version the upgrade verified, and a member
/// with no verified version was not placed.
/// What: pairs each placed member with its outcome's `applied` version and skips
/// one without.
/// Test: This is the test.
#[test]
fn placements_pair_each_placed_member_with_its_version() {
    let mut placed_ok = outcome("trusty-search", true, "ok");
    placed_ok.applied = Some("1.2.3".to_owned());
    let unverified = outcome("trusty-memory", true, "ok");
    let placed = vec![
        (
            "trusty-search".to_owned(),
            std::path::PathBuf::from("/b/trusty-search"),
        ),
        (
            "trusty-memory".to_owned(),
            std::path::PathBuf::from("/b/trusty-memory"),
        ),
    ];
    let placements = placements_of(&[placed_ok, unverified], &placed);
    assert_eq!(placements.len(), 1);
    assert_eq!(placements[0].crate_name, "trusty-search");
    assert_eq!(placements[0].version, "1.2.3");
}

/// A finisher that records and audits nothing, for tests about other steps.
fn no_audit(_: &[Placement], _: bool) -> Option<DeploymentAudit> {
    None
}

/// Why: #10607 review — removing the upgrade's record-and-audit call left every
/// test green.
/// What: the applied report hands `finish` the placed members with the audit on,
/// and a drift audit it returns turns the upgrade's exit code to 2.
/// Test: This is the test.
#[test]
fn upgrade_records_and_audits_what_it_placed_10607() {
    use crate::commands::content_step::tests::FakeRunner;
    use crate::commands::deployment_record::{DriftFinding, DriftKind};
    let seen = std::cell::RefCell::new(Vec::new());
    let finish = |placements: &[Placement], verify: bool| {
        seen.borrow_mut().push((
            placements
                .iter()
                .map(|p| p.crate_name.clone())
                .collect::<Vec<_>>(),
            verify,
        ));
        Some(DeploymentAudit {
            state: "drifted",
            findings: vec![DriftFinding {
                member: "trusty-search".to_owned(),
                kind: DriftKind::RunningVersion,
                detail: String::new(),
            }],
        })
    };
    let mut upgraded = outcome("trusty-search", true, "upgraded");
    upgraded.applied = Some("1.2.3".to_owned());
    let placed = vec![(
        "trusty-search".to_owned(),
        std::path::PathBuf::from("/b/trusty-search"),
    )];
    let report = applied_with_content(
        vec![candidate()],
        vec![upgraded],
        &placed,
        &FakeRunner::succeeding(),
        true,
        &finish,
    );
    assert_eq!(*seen.borrow(), [(vec!["trusty-search".to_owned()], true)]);
    assert_eq!(report.deployment.as_ref().map(|a| a.state), Some("drifted"));
    assert_eq!(report.exit_code(), 2);
}

/// Why (#12470 critic HIGH): `tctl upgrade` takes the same cargo fallback as
/// `tctl install` when the archive lacks the converter, and `cargo install
/// trusty-summarizer` builds the CLI alone; an advancing `--version` reported
/// the upgrade as done with no converter.
/// What: a CLI-only archive yields the fallback; a cargo step that "succeeds"
/// by placing a 0.2.0 CLI stub (no converter) over 0.1.0 must still fail
/// `upgrade_via_cargo` with an error naming the converter.
/// Test: This is the test.
#[tokio::test]
async fn a_cli_only_cargo_fallback_fails_the_upgrade_naming_the_converter() {
    use crate::download::summarizer_release_tests::{cli_only_archive_fallback, summarizer_stub};
    cli_only_archive_fallback().await;
    let c = UpdateCandidate {
        crate_name: "trusty-summarizer".to_owned(),
        binary: "trusty-summarizer".to_owned(),
        installed: Some("0.1.0".to_owned()),
        latest: "0.2.0".to_owned(),
        daemon: false,
        is_install: false,
    };
    let cargo_bin = tempfile::tempdir().unwrap();
    let bin_path = cargo_bin.path().join("trusty-summarizer");
    let cargo_step = async {
        summarizer_stub(cargo_bin.path(), "0.2.0");
        Ok(())
    };
    let result = upgrade_via_cargo(&c, &bin_path, cargo_step).await;
    let Err(e) = result else {
        panic!("a CLI-only cargo fallback must not report the upgrade done")
    };
    assert!(
        e.to_string().contains("trusty-summarizer-convert"),
        "the error must name the converter: {e:#}"
    );
}

/// Why (#13675): a broker that still runs the old trusty-browser after
/// `tctl upgrade` placed a new one must not read as a clean upgrade, and it
/// must not fail the other members' rows.
/// What: a trusty-browser outcome with `service_ok: false` beside a clean
/// member keeps both `ok`, flips `all_ok` and exits 2; the same report with
/// the step clean is `all_ok`.
/// Test: This is the test.
#[test]
fn a_broker_left_on_the_old_binary_is_not_clean_13675() {
    let browser = |service_ok| UpgradeOutcome {
        service_ok,
        service_detail: "trusty-browser: the com.trusty.browser broker was NOT restarted"
            .to_owned(),
        ..outcome("trusty-browser", true, "upgraded 0.12.0 → 0.13.0")
    };
    let report = UpgradeReport::applied(
        vec![candidate()],
        vec![outcome("tga", true, ""), browser(false)],
    );
    assert!(report.members.iter().all(|m| m.ok), "no member row fails");
    assert!(!report.all_ok, "a broker on the old binary is not clean");
    assert_eq!(report.exit_code(), 2);
    let clean = UpgradeReport::applied(
        vec![candidate()],
        vec![outcome("tga", true, ""), browser(true)],
    );
    assert!(clean.all_ok);
}

/// Why (#13770): a bare `tctl upgrade` treated an absent trusty-review as an
/// install and put it on every host. A present but broken review binary must
/// still be repaired.
/// What: over the bare scope with review's binary absent, no candidate names
/// trusty-review. Over the scope with it present but answering no version
/// (`installed` is `None`), review is an install candidate, as before.
/// Test: This is the test.
#[tokio::test]
async fn bare_upgrade_skips_an_absent_review_and_repairs_a_broken_one_13770() {
    use crate::commands::stable_set::{default_scope_with, stable_set, StableMember};
    async fn check(set: Vec<StableMember>) -> CheckOutcome {
        crate::commands::update_engine::check_candidates_with(
            &set,
            |_| None,
            |_| async { Ok(Some("99.0.0".to_owned())) },
        )
        .await
    }
    let absent = check(default_scope_with(stable_set(), |m| !m.is_opt_in())).await;
    let offered: Vec<&str> = absent
        .candidates
        .iter()
        .map(|c| c.crate_name.as_str())
        .collect();
    assert!(!offered.contains(&"trusty-review"), "{offered:?}");
    assert!(offered.contains(&"trusty-search"), "{offered:?}");

    let broken = check(default_scope_with(stable_set(), |_| true)).await;
    let review = broken
        .candidates
        .iter()
        .find(|c| c.crate_name == "trusty-review")
        .expect("a present but broken review is still upgraded");
    assert!(
        review.is_install && review.installed.is_none(),
        "{review:?}"
    );
}

/// The running release candidate of the #14085 report.
#[cfg(unix)]
const RC: &str = "0.19.0-rc.3";

/// The newest stable release when that candidate ran.
#[cfg(unix)]
const STABLE: &str = "0.18.0";

/// The installer's upgrade candidate, as a probe that found `installed` lists it.
#[cfg(unix)]
fn installer_candidate(installed: Option<&str>, latest: &str) -> UpdateCandidate {
    UpdateCandidate {
        crate_name: "trusty-installer".to_owned(),
        binary: "trusty-installer".to_owned(),
        installed: installed.map(str::to_owned),
        latest: latest.to_owned(),
        daemon: false,
        is_install: installed.is_none(),
    }
}

/// Upgrade `c` in `dir` as the `running` installer, with a cargo step that
/// would place `cargo_version`; returns the result and whether the step ran.
#[cfg(unix)]
async fn upgrade_installer(
    fixture: &InstallerFixture,
    dir: &std::path::Path,
    running: &str,
    c: &UpdateCandidate,
    cargo_version: &str,
) -> (anyhow::Result<UpgradeDetail>, bool) {
    let ran = std::cell::Cell::new(false);
    let result = upgrade_one_in(
        c,
        std::ffi::OsStr::new(""),
        &mut Signer::default(),
        &fixture.place(dir, running),
        |_| fake_cargo_install(dir, cargo_version, &ran),
    )
    .await;
    (result, ran.get())
}

/// Why: #14085 — `tctl upgrade` read the installed version from the
/// `trusty-installer` on PATH, so a missing one became 0.0.0 and an older
/// release was offered over the running rc at `tctl`.
/// What: the rc only at `tctl`, the rc beside an older stable build, and a
/// newer foreign `tctl`; with crates.io at 0.18.0 the installer is offered in
/// none of them, while an absent trusty-mpm still is.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_older_release_is_not_offered_over_the_installer_at_tctl() {
    let fixture = InstallerFixture::serve(Some(STABLE), Some(STABLE)).await;
    let members: Vec<_> = crate::commands::stable_set::stable_set()
        .into_iter()
        .filter(|m| ["trusty-mpm", "trusty-installer"].contains(&m.crate_name.as_str()))
        .collect();
    for (at_installer, at_tctl) in [(None, RC), (Some("0.17.0"), RC), (None, "9.9.9")] {
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], at_tctl);
        if let Some(version) = at_installer {
            place_installer(dir.path(), &["trusty-installer"], version);
        }
        let out = crate::commands::update_engine::check_candidates_in(
            &members,
            &fixture.place(dir.path(), RC),
            |_| None,
            |_| async { Ok(Some(STABLE.to_owned())) },
        )
        .await;
        let offered: Vec<&str> = out
            .candidates
            .iter()
            .map(|c| c.crate_name.as_str())
            .collect();
        assert_eq!(offered, ["trusty-mpm"], "{at_installer:?} {at_tctl}");
        assert!(out.failures.is_empty(), "{:?}", out.failures);
    }
}

/// Why: #14085 — the write itself must hold the floor, whatever the listing
/// said: PATH and the install directory can name different copies.
/// What: a candidate listed as absent, over the rc only at `tctl`, the rc
/// beside an older stable build, and a newer foreign `tctl`. Each upgrade is
/// refused as `NewerInstalled`, runs no cargo step and changes no file.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_upgrade_never_replaces_a_newer_installer_at_tctl() {
    let fixture = InstallerFixture::serve(Some(STABLE), Some(STABLE)).await;
    for (at_installer, at_tctl) in [(None, RC), (Some(STABLE), RC), (None, "9.9.9")] {
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], at_tctl);
        if let Some(version) = at_installer {
            place_installer(dir.path(), &["trusty-installer"], version);
        }
        let before = dir_snapshot(&[dir.path()]);
        let c = installer_candidate(None, STABLE);
        let (result, ran) = upgrade_installer(&fixture, dir.path(), RC, &c, STABLE).await;
        assert_eq!(dir_snapshot(&[dir.path()]), before, "{at_tctl} replaced");
        assert!(!ran, "cargo install ran over {at_tctl}");
        let e = result.err().expect("an older release must be refused");
        assert!(
            matches!(
                e.downcast_ref::<DowngradeRefusal>(),
                Some(DowngradeRefusal::NewerInstalled { installed, .. }) if installed == at_tctl
            ),
            "{e:#}"
        );
    }
}

/// Why: #14085 Fail-Open Check — an unreadable `tctl` may be the newer build,
/// and an unreachable release list used to reach `cargo install` unguarded.
/// What: an unreadable `tctl` is `UnreadableInstalled`; with both sources
/// unreachable over the rc the error is `UnknownTarget`; an older crates.io
/// release is `NewerInstalled`. No cargo step runs and no file changes.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_upgrade_that_cannot_prove_the_version_writes_nothing() {
    type Expect = fn(&DowngradeRefusal) -> bool;
    let cases: [(Option<&str>, Option<&str>, &str, Expect); 3] = [
        (Some("0.20.0"), Some("0.20.0"), "2.0", |e| {
            matches!(e, DowngradeRefusal::UnreadableInstalled { .. })
        }),
        (None, None, RC, |e| {
            matches!(e, DowngradeRefusal::UnknownTarget { .. })
        }),
        (None, Some(STABLE), RC, |e| {
            matches!(e, DowngradeRefusal::NewerInstalled { .. })
        }),
    ];
    for (release, crates_io, at_tctl, expected) in cases {
        let fixture = InstallerFixture::serve(release, crates_io).await;
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], at_tctl);
        let before = dir_snapshot(&[dir.path()]);
        let c = installer_candidate(None, "0.20.0");
        let (result, ran) = upgrade_installer(&fixture, dir.path(), RC, &c, STABLE).await;
        assert!(!ran, "{release:?} {crates_io:?}: cargo install ran");
        assert_eq!(dir_snapshot(&[dir.path()]), before, "{at_tctl} replaced");
        let e = result.err().expect("an unproven version must be refused");
        assert!(
            e.downcast_ref::<DowngradeRefusal>().is_some_and(expected),
            "{release:?} {crates_io:?}: {e:#}"
        );
    }
}

/// Why: #14085 — the floor must not stop a real upgrade of the installer.
/// What: 2.0.0 over a running 2.0.0-rc.3 at `tctl`, from the archive and, with
/// GitHub unreachable, from the cargo step; both names then hold 2.0.0.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_final_release_still_upgrades_its_own_candidate_at_tctl() {
    let rc = "2.0.0-rc.3";
    for (release, by_cargo) in [(Some("2.0.0"), false), (None, true)] {
        let fixture = InstallerFixture::serve(release, Some("2.0.0")).await;
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], rc);
        let c = installer_candidate(Some(rc), "2.0.0");
        let (result, ran) = upgrade_installer(&fixture, dir.path(), rc, &c, "2.0.0").await;
        let detail = result.unwrap_or_else(|e| panic!("by_cargo={by_cargo}: {e:#}"));
        assert_eq!((detail.applied.as_str(), ran), ("2.0.0", by_cargo));
        for name in ["trusty-installer", "tctl"] {
            let text = std::fs::read_to_string(dir.path().join(name)).unwrap();
            assert!(text.contains("installer 2.0.0'"), "{name}: {text:?}");
        }
    }
}

/// Why: #14085 — a second run can place a newer build while this one downloads
/// its archive.
/// What: 2.0.0 is downloaded over 1.9.0 while 2.1.0 lands at `tctl`; the upgrade
/// is refused as `NewerInstalled`, runs no cargo step, and replaces neither name.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_newer_build_placed_during_the_download_stays_and_fails_the_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    place_installer(dir.path(), &["trusty-installer", "tctl"], "1.9.0");
    let bin = dir.path().to_owned();
    let second_run = move || place_installer(&bin, &["tctl"], "2.1.0");
    let fixture = InstallerFixture::serve_during(Some("2.0.0"), Some("2.2.0"), second_run).await;
    let c = installer_candidate(Some("1.9.0"), "2.0.0");
    let (result, ran) = upgrade_installer(&fixture, dir.path(), "1.9.0", &c, "2.2.0").await;
    for (name, want) in [("trusty-installer", "1.9.0"), ("tctl", "2.1.0")] {
        let text = std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(text.contains(want), "{name} was replaced: {text:?}");
    }
    assert!(!ran, "cargo install ran");
    let e = result.err().expect("the upgrade must not report success");
    assert!(
        matches!(
            e.downcast_ref::<DowngradeRefusal>(),
            Some(DowngradeRefusal::NewerInstalled { installed, .. }) if installed == "2.1.0"
        ),
        "{e:#}"
    );
}

/// Why: #14085 — the guard approved crates.io's 2.0.0 and dropped it, so cargo
/// resolved again; and with no listed version any build cargo placed passed.
/// What: with GitHub unreachable the cargo step receives exactly 2.0.0; a step
/// that places 1.9.0 instead fails the upgrade.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_upgrade_by_cargo_places_only_the_approved_version() {
    let fixture = InstallerFixture::serve(None, Some("2.0.0")).await;
    for (landed, want_ok) in [("2.0.0", true), ("1.9.0", false)] {
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], "2.0.0-rc.3");
        let pin = std::cell::RefCell::new(None);
        let result = upgrade_one_in(
            &installer_candidate(None, "2.0.0"),
            std::ffi::OsStr::new(""),
            &mut Signer::default(),
            &fixture.place(dir.path(), "2.0.0-rc.3"),
            |approved| {
                *pin.borrow_mut() = approved;
                lagging_cargo_install(dir.path(), None, landed)
            },
        )
        .await;
        assert_eq!(pin.borrow().as_deref(), Some("2.0.0"), "the approved pin");
        assert_eq!(result.is_ok(), want_ok, "{landed}: {:?}", result.err());
    }
}

/// Why: #14085 — the floor must only remove an older release from the listing.
/// With the rc only at `tctl`, `trusty-installer` reads as absent and its final
/// release is offered; reading the rc instead hid it.
/// What: with crates.io at 2.0.0 and 2.0.0-rc.3 running, the installer is
/// offered as an install when the rc is only at `tctl`, and is not listed when
/// the probe reads the rc at `trusty-installer`.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_final_release_is_offered_when_the_rc_is_only_at_tctl() {
    let fixture = InstallerFixture::serve(None, None).await;
    let members: Vec<_> = crate::commands::stable_set::stable_set()
        .into_iter()
        .filter(|m| m.crate_name == "trusty-installer")
        .collect();
    let rc = "2.0.0-rc.3";
    let offer = installer_candidate(None, "2.0.0");
    for (name, probed, want) in [
        ("tctl", None, vec![offer]),
        ("trusty-installer", Some(rc.to_owned()), vec![]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &[name], rc);
        let out = crate::commands::update_engine::check_candidates_in(
            &members,
            &fixture.place(dir.path(), rc),
            |_| probed.clone(),
            |_| async { Ok(Some("2.0.0".to_owned())) },
        )
        .await;
        assert_eq!(out.candidates, want, "the rc is at {name}");
        assert!(out.failures.is_empty(), "{:?}", out.failures);
    }
}

/// Why: #14085 — with nothing at the destination, the running rc alone must
/// stop an older release, and the user must read why it was not offered.
/// What: an empty destination and crates.io at 0.18.0. The upgrade is refused
/// as `RunningNewer` with nothing written, from either source; the listing
/// drops the installer and prints, at the default log level, both versions and
/// that nothing was written.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_older_release_into_an_empty_destination_is_refused_and_said() {
    let dir = tempfile::tempdir().unwrap();
    let c = installer_candidate(None, STABLE);
    for release in [Some(STABLE), None] {
        let fixture = InstallerFixture::serve(release, Some(STABLE)).await;
        let (result, ran) = upgrade_installer(&fixture, dir.path(), RC, &c, STABLE).await;
        assert!(!ran, "{release:?}: cargo install ran");
        assert!(dir_snapshot(&[dir.path()]).is_empty(), "{release:?}");
        let e = result.err().expect("an older release must be refused");
        assert!(
            matches!(
                e.downcast_ref::<DowngradeRefusal>(),
                Some(DowngradeRefusal::RunningNewer { .. })
            ),
            "{release:?}: {e:#}"
        );
    }

    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::sync::Arc::new(log.reopen().unwrap()))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let fixture = InstallerFixture::serve(None, None).await;
    let members: Vec<_> = crate::commands::stable_set::stable_set()
        .into_iter()
        .filter(|m| m.crate_name == "trusty-installer")
        .collect();
    let out = crate::commands::update_engine::check_candidates_in(
        &members,
        &fixture.place(dir.path(), RC),
        |_| None,
        |_| async { Ok(Some(STABLE.to_owned())) },
    )
    .await;
    drop(guard);
    assert!(out.candidates.is_empty(), "{:?}", out.candidates);
    let shown = std::fs::read_to_string(log.path()).unwrap();
    for want in [RC, STABLE, "nothing was written"] {
        assert!(shown.contains(want), "{want:?} missing from {shown:?}");
    }
}
