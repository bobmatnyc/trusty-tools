//! Unit tests for the `verify_tail` module.
//!
//! Why: Keeping tests in a sibling file rather than inline in `verify_tail.rs`
//! lets the definition file stay under the 500-SLOC production cap
//! (CLAUDE.md / `scripts/check_line_cap.sh`) while retaining full coverage —
//! mirrors the `install.rs` / `install_tests.rs` split. `verify_tail.rs`
//! previously stayed under the cap by splitting `verify_launchd_state.rs`
//! out of it (#3836 code-critic MEDIUM fix); it grew past the cap again once
//! the #3849 code-critic MEDIUM 1 + MEDIUM 2 fixes (bounded post-fallback
//! re-poll + an injectable `ServiceEnv` for the `NotLoaded` second-layer
//! repair, plus their four new unit tests) landed, so tests move out here.
//!
//! Test: `cargo test -p trusty-installer` runs all tests in this file.

use super::*;

fn row(member: &str, health: &str) -> VerifyRow {
    VerifyRow {
        member: member.to_owned(),
        health: health.to_owned(),
        kickstarted: false,
        required: true,
        soft: false,
        budget_exhausted: false,
        down_state: None,
        verify_bootstrapped: false,
        not_applicable: None,
    }
}

/// Like `row`, but marks the member OPTIONAL (graceful-degrade,
/// demo-critical fix).
fn optional_row(member: &str, health: &str) -> VerifyRow {
    VerifyRow {
        required: false,
        ..row(member, health)
    }
}

/// A [`StableMember`] shaped like the launchd daemons #4246 is about.
///
/// Why: the two `verify_one_with` tests need a member whose strategy is
/// `Launchd` (so the kickstart branch is reachable) and whose binary is
/// resolvable but has no documented port or live daemon — see
/// `test_support::PROBEABLE_BINARY` for why that combination is required.
fn launchd_member(binary: &str) -> StableMember {
    StableMember {
        crate_name: binary.to_owned(),
        binary: binary.to_owned(),
        daemon: true,
        manage: ManageStrategy::Launchd,
        required: true,
        soft: false,
        internal: false,
        no_contract_verbs: false,
    }
}

/// Recording [`Kickstarter`] fake (#4246) — the seam that makes "did this
/// restart a healthy daemon?" an assertable question. Never touches `launchctl`.
#[derive(Default)]
struct FakeKickstarter {
    calls: std::cell::RefCell<Vec<String>>,
}

impl Kickstarter for FakeKickstarter {
    fn kickstart(&self, binary: &str) -> bool {
        self.calls.borrow_mut().push(binary.to_owned());
        true
    }
}

/// Why: only a CONFIRMED-down LAUNCHD daemon is the #2498 failure signature.
/// #4246 changed the input from a hand-typed string to a typed `ProbeOutcome`
/// and the condition to `is_confirmed_down` — a transport-level observation.
///
/// #4925 MADE THE `OwnVerb` ROW LOAD-BEARING FOR A LIVE CODE PATH. It used to be
/// hypothetical: `probe_member_health` returned `Unprobeable` for trusty-mpm, so
/// no `OwnVerb` member could reach `is_confirmed_down()` and this row asserted
/// about a state production never produced. mpm is now probed over HTTP, so a
/// genuinely-stopped mpm DOES arrive here as `Refused` — and this row is the
/// assertion that it is still refused a `launchctl kickstart -k` against
/// `com.trusty.mpm`, a label that does not exist on any host. Flipping it green
/// would mean firing a destructive repair at a nonexistent launchd job.
/// What: asserts the truth table across outcome x manage-strategy, including the
/// mirror property that a genuinely-refusing daemon IS still repaired.
/// Test: This is the test.
#[test]
fn needs_kickstart_only_for_confirmed_down_launchd() {
    for confirmed in [ProbeOutcome::Refused, ProbeOutcome::Timeout] {
        assert!(
            needs_kickstart(&confirmed, ManageStrategy::Launchd),
            "{confirmed:?} on a launchd member must still be repaired"
        );
        assert!(
            !needs_kickstart(&confirmed, ManageStrategy::OwnVerb),
            "#4925: a confirmed-down mpm is now REACHABLE and must never be \
             eligible for `launchctl kickstart -k com.trusty.mpm` — no such label \
             exists ({confirmed:?})"
        );
        assert!(!needs_kickstart(&confirmed, ManageStrategy::None));
    }

    let serving = ProbeOutcome::Serving {
        status: "ok".to_owned(),
        version: None,
    };
    assert!(!needs_kickstart(&serving, ManageStrategy::Launchd));
    assert!(!needs_kickstart(
        &ProbeOutcome::NotInstalled,
        ManageStrategy::Launchd
    ));
    assert!(!needs_kickstart(
        &ProbeOutcome::Unprobeable,
        ManageStrategy::Launchd
    ));
}

/// Why: THE #4246 gate. A schema mismatch, an unusable response, a squatter on a
/// documented port, or a local probe failure all mean *something* answered (or
/// that we never looked) — restarting on any of them is a guess, and
/// `kickstart -k` costs trusty-search's unflushed HNSW vectors. Before the fix
/// every one of these was literally the string `"down"` and fired the restart.
/// What: asserts each non-transport outcome is refused a kickstart even on a
/// `Launchd` member — the strategy that CAN be kickstarted.
/// Test: This is the test.
#[test]
fn needs_kickstart_never_fires_on_a_schema_problem() {
    for benign in [
        ProbeOutcome::BadEnvelope {
            got: r#"{"daemon":"running"}"#.to_owned(),
        },
        ProbeOutcome::HttpError { status: 500 },
        ProbeOutcome::NoAddress,
        ProbeOutcome::ProbeFailed {
            detail: "no runtime".to_owned(),
        },
        ProbeOutcome::Serving {
            status: "degraded".to_owned(),
            version: None,
        },
    ] {
        assert!(
            !needs_kickstart(&benign, ManageStrategy::Launchd),
            "{benign:?} must never authorise `launchctl kickstart -k`"
        );
    }
}

/// Why: **THE regression test for #4246's actual harm.** Every `tctl install`
/// hard-restarted a fully healthy stack, because `probe_member_health` shelled
/// out to a `health --json` verb no daemon implements, read the failure as
/// `down`, and `verify_one` kickstarted on it. The pre-existing
/// `needs_kickstart_only_for_down_launchd` passed the whole time, because it fed
/// the predicate a hand-typed `"down"` — the predicate was never wrong; the probe
/// manufactured its input. Only a test that runs the REAL probe against a stubbed
/// healthy daemon and then asserts the restart decision closes that loop.
///
/// What: plants a real `http_addr` pointing at a stub answering
/// `200 {"status":"ok"}`, runs `verify_one_with` for a `Launchd` member with the
/// full poll budget, and asserts ZERO kickstart calls — plus a `healthy` row with
/// no down-state diagnosis and no bootstrap fallback, so no `launchctl` was
/// touched at all.
/// Test: This is the test.
#[test]
fn verify_one_does_not_kickstart_a_healthy_launchd_daemon() {
    use crate::commands::test_support as ts;
    let _guard = ts::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let addr = ts::stub_seq_blocking(vec![(
        "HTTP/1.1 200 OK",
        r#"{"status":"ok","version":"0.39.0"}"#,
    )]);
    let dir = ts::stub_data_dir(ts::PROBEABLE_BINARY, &addr);

    let kicks = FakeKickstarter::default();
    let row = verify_one_with(
        &launchd_member(ts::PROBEABLE_BINARY),
        AGGREGATE_POLL_BUDGET,
        &kicks,
        true,
    );
    ts::clear_data_dir_override(&dir);

    assert!(
        kicks.calls.borrow().is_empty(),
        "a healthy daemon must NEVER be kickstarted — got {:?}",
        kicks.calls.borrow()
    );
    assert_eq!(row.health, health_str::HEALTHY);
    assert!(!row.kickstarted);
    assert_eq!(row.down_state, None, "a healthy member needs no diagnosis");
    assert!(!row.verify_bootstrapped);
    assert!(!row.budget_exhausted);
}

/// Why: the mirror of the test above, so the fix cannot degenerate into "never
/// repair anything" — the #2498 failure signature (`launchctl bootstrap`
/// succeeded, `RunAtLoad` never fired) must STILL be repaired. This is the
/// regression that a naive "gate on confirmed-down without changing the
/// transport" would have shipped: an outage that persists.
///
/// What: plants an `http_addr` at `dead_addr` (#9613; its connect fails, so the
/// probe genuinely observes `Refused`), and asserts exactly one kickstart for
/// this member. `remaining_budget` is 1s deliberately: `bounded_attempts(1s)` is
/// 1, so the post-kickstart poll takes exactly one more probe and ZERO
/// `POLL_INTERVAL` sleeps, keeping the test fast. The trailing `NotLoaded`
/// diagnosis comes from a read-only `launchctl list` against a label that exists
/// nowhere, and the #3841 fallback is a no-op because no plist is present — so
/// nothing here bootstraps or restarts a real service.
/// Test: This is the test.
#[test]
fn verify_one_kickstarts_a_genuinely_down_launchd_daemon() {
    use crate::commands::test_support as ts;
    let _guard = ts::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = ts::stub_data_dir(ts::PROBEABLE_BINARY, &ts::dead_addr());

    let kicks = FakeKickstarter::default();
    let row = verify_one_with(
        &launchd_member(ts::PROBEABLE_BINARY),
        Duration::from_secs(1),
        &kicks,
        true,
    );
    ts::clear_data_dir_override(&dir);

    assert_eq!(
        kicks.calls.borrow().as_slice(),
        [ts::PROBEABLE_BINARY.to_owned()],
        "a genuinely refusing daemon must still get its one #2498 kickstart"
    );
    assert!(row.kickstarted);
    assert_eq!(row.health, health_str::DOWN);
    assert_eq!(
        row.down_state,
        Some(DownState::NotLoaded),
        "an unloaded label diagnoses as NotLoaded on every platform"
    );
    assert!(
        !row.verify_bootstrapped,
        "with no plist on disk the #3841 fallback must not run"
    );
}

/// Why: #12875 — on Linux nothing starts a launchd member or the trusty-mpm
/// supervisor, so every such daemon read `down` and `tctl install` exited 2
/// with nothing broken.
/// What: with `launchd: false`, a refused `Launchd` member and a refused
/// `OwnVerb` member each get a "not applicable on Linux" row read `skipped`
/// (#14016), no kickstart and no poll, and a report of only those rows verifies.
/// Test: This is the test.
#[test]
fn verify_one_off_macos_excuses_a_refused_launchd_daemon_12875() {
    use crate::commands::test_support as ts;
    let _guard = ts::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = ts::stub_data_dir(ts::PROBEABLE_BINARY, &ts::dead_addr());

    let kicks = FakeKickstarter::default();
    let launchd = launchd_member(ts::PROBEABLE_BINARY);
    let own_verb = StableMember {
        manage: ManageStrategy::OwnVerb,
        ..launchd_member(ts::PROBEABLE_BINARY)
    };
    let rows: Vec<VerifyRow> = [launchd, own_verb]
        .iter()
        .map(|m| verify_one_with(m, AGGREGATE_POLL_BUDGET, &kicks, false))
        .collect();
    ts::clear_data_dir_override(&dir);

    assert!(
        kicks.calls.borrow().is_empty(),
        "{:?}",
        kicks.calls.borrow()
    );
    for row in &rows {
        assert_eq!(
            row.not_applicable.as_deref(),
            Some(crate::commands::not_applicable::NO_LAUNCHD),
            "{row:?}"
        );
        // #14016: the row reads `skipped`, not `down`.
        assert_eq!(row.health, health_str::SKIPPED);
        assert!(!row.kickstarted && row.down_state.is_none(), "{row:?}");
        assert!(
            optional_annotation(row).contains("not applicable on Linux"),
            "{}",
            optional_annotation(row)
        );
    }
    assert!(VerifyTailReport::build(true, rows).verified);
}

/// Why: #12875 Fail-Open Check — the Linux excuse covers "nothing listening"
/// only. A required daemon that answers with an error is a real failure on
/// every host.
/// What: with `launchd: false`, a member whose stub answers HTTP 500 gets no
/// `not_applicable` reason, and its report does not verify.
/// Test: This is the test.
#[test]
fn verify_one_off_macos_still_fails_a_daemon_that_answers_badly_12875() {
    use crate::commands::test_support as ts;
    let _guard = ts::ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let addr = ts::stub_seq_blocking(vec![(
        "HTTP/1.1 500 Internal Server Error",
        r#"{"error":"boom"}"#,
    )]);
    let dir = ts::stub_data_dir(ts::PROBEABLE_BINARY, &addr);

    let kicks = FakeKickstarter::default();
    let row = verify_one_with(
        &launchd_member(ts::PROBEABLE_BINARY),
        AGGREGATE_POLL_BUDGET,
        &kicks,
        false,
    );
    ts::clear_data_dir_override(&dir);

    assert_eq!(row.not_applicable, None, "{row:?}");
    assert_eq!(row.health, health_str::DOWN);
    assert!(
        kicks.calls.borrow().is_empty(),
        "an answer is never kickstarted"
    );
    assert!(!VerifyTailReport::build(true, vec![row]).verified);
}

/// Why: the JSON envelope is a contract; pin its shape.
/// What: builds a report and asserts the keys.
/// Test: This is the test.
#[test]
fn report_serialises() {
    let report = VerifyTailReport::build(true, vec![row("trusty-search", "healthy")]);
    let v = serde_json::to_value(&report).expect("serialises");
    assert_eq!(v["command"], "install.verify");
    assert_eq!(v["ensure_ok"], true);
    assert_eq!(v["verified"], true);
    assert_eq!(v["members"][0]["member"], "trusty-search");
}

/// Why: THE #2560 safety property — a down/missing daemon OR a failed
/// ensure pass must both flip `verified` to `false`; only when BOTH are
/// clean is the install considered verified.
/// What: exercises each failure axis independently.
/// Test: This is the test.
#[test]
fn verified_requires_ensure_and_health() {
    let ensure_failed = VerifyTailReport::build(false, vec![row("trusty-search", "healthy")]);
    assert!(!ensure_failed.verified, "a failed ensure must not verify");

    let health_failed = VerifyTailReport::build(true, vec![row("trusty-search", "down")]);
    assert!(!health_failed.verified, "a down daemon must not verify");

    let not_installed =
        VerifyTailReport::build(true, vec![row("trusty-search", health_str::NOT_INSTALLED)]);
    assert!(!not_installed.verified, "not_installed must not verify");

    let both_ok = VerifyTailReport::build(true, vec![row("trusty-search", "healthy")]);
    assert!(both_ok.verified);
}

/// Why: `stale` (running, below version floor) and `unknown` (no probeable
/// transport) must NOT fail verification — mirrors
/// `stack::health::HealthReport`'s degrade policy exactly.
///
/// #4925: the POLICY under test is unchanged and still live, but its trusty-mpm
/// EXEMPLAR is now hypothetical. mpm is probed over HTTP, so production no longer
/// hands this function an `unknown` mpm row — a stopped mpm arrives as `down` and
/// correctly fails (see `required_mpm_reporting_down_fails_verification`). The row
/// is kept rather than swapped for a `None`-strategy member because this is a pure
/// test of `build`'s string policy over hand-written rows: it asserts that
/// `unknown` is tolerated whoever reports it, which is exactly the property #4847
/// is still arguing about and which must not be lost by accident here.
/// What: a report with only stale/unknown members still verifies.
/// Test: This is the test.
#[test]
fn verified_tolerates_stale_and_unknown() {
    let report = VerifyTailReport::build(
        true,
        vec![
            row("trusty-search", health_str::STALE),
            row("trusty-mpm", health_str::UNKNOWN),
        ],
    );
    assert!(report.verified);
}

/// Why (#4925): THE gate that was unreachable before this change. `verify_tail`
/// filters on `m.daemon` and trusty-mpm is `daemon: true`, so mpm was always
/// probed and always landed a row here — but the row read `unknown`, and
/// `build`'s required-member gate rejects only `down`/`not_installed`. mpm being
/// `required: true` was therefore inert: an install that left mpm dead printed
/// VERIFIED and exited 0. Now that the probe yields `down`, mpm's `required` flag
/// finally has effect, and this test is what pins the accepted consequence.
/// What: a REQUIRED trusty-mpm row reporting `down` flips `verified` to `false`;
/// the same row `healthy` verifies, so it is the health and not the member name
/// doing the work.
/// Test: This is the test.
#[test]
fn required_mpm_reporting_down_fails_verification() {
    let dead_mpm = VerifyTailReport::build(
        true,
        vec![
            row("trusty-search", health_str::HEALTHY),
            row("trusty-mpm", health_str::DOWN),
        ],
    );
    assert!(
        !dead_mpm.verified,
        "a required member reporting `down` must fail verification — mpm is \
         `required: true` and is no longer exempt via `unknown` (#4925)"
    );

    let live_mpm = VerifyTailReport::build(
        true,
        vec![
            row("trusty-search", health_str::HEALTHY),
            row("trusty-mpm", health_str::HEALTHY),
        ],
    );
    assert!(live_mpm.verified);
}

/// Why (#10042): the verify tail gates on the same rule as the install report,
/// so a producer's soft bus being down must not fail an OPTIONAL producer's
/// verification either.
/// What: an optional producer healthy plus a soft bus down is verified; the
/// same bus down without the soft mark fails, as the all-optional rule says.
/// Test: This is the test.
#[test]
fn a_down_soft_bus_never_fails_verification() {
    let soft_bus = VerifyRow {
        soft: true,
        ..optional_row("trusty-events", health_str::DOWN)
    };
    let report = VerifyTailReport::build(
        true,
        vec![
            optional_row("trusty-analyze", health_str::HEALTHY),
            soft_bus,
        ],
    );
    assert!(report.verified, "a soft member never gates verification");
    let named = VerifyTailReport::build(
        true,
        vec![
            optional_row("trusty-analyze", health_str::HEALTHY),
            optional_row("trusty-events", health_str::DOWN),
        ],
    );
    assert!(!named.verified, "a non-soft optional row still gates");
}

/// Why: THE demo-critical fix — an OPTIONAL daemon member (e.g.
/// `trusty-console` never installed because it has no prebuilt for this
/// platform) being `down`/`not_installed` must NOT fail `verified`; only
/// a REQUIRED member's bad health may.
/// What: a report mixing a healthy REQUIRED member with a `down` and a
/// `not_installed` OPTIONAL member still verifies; a `down` REQUIRED
/// member alongside a healthy OPTIONAL one does not.
/// Test: This is the test.
#[test]
fn verified_ignores_optional_down_member() {
    let degraded = VerifyTailReport::build(
        true,
        vec![
            row("trusty-search", health_str::HEALTHY),
            optional_row("trusty-console", health_str::DOWN),
            optional_row("tga", health_str::NOT_INSTALLED),
        ],
    );
    assert!(
        degraded.verified,
        "an optional member's bad health must not fail verification"
    );

    let genuinely_failed = VerifyTailReport::build(
        true,
        vec![
            row("trusty-search", health_str::DOWN),
            optional_row("trusty-console", health_str::HEALTHY),
        ],
    );
    assert!(
        !genuinely_failed.verified,
        "a required member's bad health must still fail verification"
    );
}

/// Why (#5806): the same vacuous truth `InstallReport::build` was fixed for,
/// surviving one file over. `filter(required).all(…)` over zero required rows
/// is `true`, so `verified` collapsed to `ensure_ok` — `tctl install
/// trusty-analyze trusty-console` selects two daemons, both OPTIONAL, and
/// reported VERIFIED with both of them `down`.
/// What: asserts an all-OPTIONAL daemon selection whose members are `down` /
/// `not_installed` does NOT verify, and that the same selection all-healthy
/// still does.
/// Test: This is the test.
#[test]
fn all_optional_daemon_selection_does_not_fail_open() {
    let both_down = VerifyTailReport::build(
        true,
        vec![
            optional_row("trusty-analyze", health_str::DOWN),
            optional_row("trusty-console", health_str::NOT_INSTALLED),
        ],
    );
    assert!(
        !both_down.verified,
        "a selection with no required member gates on every member it selected"
    );

    let both_up = VerifyTailReport::build(
        true,
        vec![
            optional_row("trusty-analyze", health_str::HEALTHY),
            optional_row("trusty-console", health_str::STALE),
        ],
    );
    assert!(
        both_up.verified,
        "the fix must not turn a healthy all-optional selection into a failure"
    );
}

/// Why (#5806): the case that must NOT change with the gating fix, and the
/// reason the shared fold stays neutral on emptiness. `run_verify_tail` filters
/// to `m.daemon`, so `tctl install tga` produces ZERO rows — there is genuinely
/// no daemon health to gate on, and the install verdict is
/// `InstallReport::all_ok`'s job. Treating empty as failure here would report
/// NOT VERIFIED for a perfectly good non-daemon install.
/// What: asserts a report with no rows tracks `ensure_ok` in both directions.
/// Test: This is the test.
#[test]
fn no_daemon_rows_still_defers_to_ensure_ok() {
    assert!(VerifyTailReport::build(true, Vec::new()).verified);
    assert!(!VerifyTailReport::build(false, Vec::new()).verified);
}

/// Why: #3797 critic finding (MEDIUM, demo-relevant) — an OPTIONAL daemon
/// that is `not_installed` must read as "(optional, skipped)", not a
/// bare, alarming `not_installed` right above the green `VERIFIED` line.
/// A REQUIRED member's `not_installed` must get NO such softening
/// annotation, and a successful `kickstarted` retry must win over it.
/// (#3833: a bare `down` health with no `down_state` set no longer
/// happens in production — `verify_one` always attaches a `down_state`
/// for a down LAUNCHD member — so the `down`-specific cases moved to
/// `optional_annotation_reports_down_state` below.)
/// What: exercises the `not_installed` + `kickstarted` truth table.
/// Test: This is the test.
#[test]
fn optional_annotation_covers_not_installed_and_down() {
    assert_eq!(
        optional_annotation(&optional_row("trusty-console", health_str::NOT_INSTALLED)),
        " (optional, skipped)"
    );
    assert_eq!(
        optional_annotation(&optional_row("trusty-console", health_str::HEALTHY)),
        "",
        "a healthy optional member needs no annotation"
    );
    assert_eq!(
        optional_annotation(&row("trusty-search", health_str::NOT_INSTALLED)),
        "",
        "a REQUIRED member's not_installed health must not be softened"
    );
    let kickstarted = VerifyRow {
        kickstarted: true,
        health: health_str::HEALTHY.to_owned(),
        ..optional_row("trusty-console", health_str::HEALTHY)
    };
    assert_eq!(
        optional_annotation(&kickstarted),
        " (kickstarted)",
        "a kickstart retry that came back healthy is noted"
    );
}

/// Why: #3833 — a member still `down` after the poll wait must report
/// WHICH of the three end states it is, for both REQUIRED (plain
/// diagnosis, no softening) and OPTIONAL (still prefixed `optional,` —
/// it is informational, not an alarm) members. This must take priority
/// over the plain `kickstarted` note, since `down_state` being `Some`
/// means the kickstart did NOT resolve the problem.
/// What: exercises all three `DownState` variants for both required and
/// optional members, and confirms `down_state` wins over `kickstarted`.
/// Test: This is the test.
#[test]
fn optional_annotation_reports_down_state() {
    let with_state = |required: bool, state: DownState| VerifyRow {
        required,
        down_state: Some(state),
        ..row("trusty-memory", health_str::DOWN)
    };

    assert_eq!(
        optional_annotation(&with_state(true, DownState::NotLoaded)),
        " (not loaded)"
    );
    assert_eq!(
        optional_annotation(&with_state(false, DownState::NotLoaded)),
        " (optional, not loaded)"
    );
    assert_eq!(
        optional_annotation(&with_state(true, DownState::Crashed { exit_code: 2 })),
        " (crashed, exit 2)"
    );
    assert_eq!(
        optional_annotation(&with_state(false, DownState::Crashed { exit_code: -9 })),
        " (optional, crashed, exit -9)"
    );
    assert_eq!(
        optional_annotation(&with_state(true, DownState::StillStarting)),
        " (still starting)"
    );

    let kickstarted_but_still_down = VerifyRow {
        kickstarted: true,
        ..with_state(true, DownState::StillStarting)
    };
    assert_eq!(
        optional_annotation(&kickstarted_but_still_down),
        " (still starting)",
        "an unresolved down_state must win over the plain kickstarted note"
    );
}

/// Why: THE #3841 layer-2 safety property — the verify tail's own
/// bootstrap-fallback attempt must be visible in the human summary both
/// when it RESOLVED the member (down_state cleared back to `None`) and
/// when it was attempted but the diagnosis persists (fallback also
/// failed, or launchd still didn't pick up the label).
/// What: `verify_bootstrapped: true` with `down_state: None` reports
/// "(bootstrapped by installer)"; `verify_bootstrapped: true` with a
/// still-`Some` `down_state` appends ", fallback attempted" to the
/// existing diagnosis phrase; `verify_bootstrapped: false` (the default)
/// changes nothing versus the pre-#3841 behaviour.
/// Test: This is the test.
#[test]
fn optional_annotation_reports_verify_bootstrapped() {
    let resolved = VerifyRow {
        verify_bootstrapped: true,
        health: health_str::HEALTHY.to_owned(),
        ..row("trusty-memory", health_str::HEALTHY)
    };
    assert_eq!(
        optional_annotation(&resolved),
        " (bootstrapped by installer)"
    );

    let still_broken = VerifyRow {
        verify_bootstrapped: true,
        down_state: Some(DownState::NotLoaded),
        ..row("trusty-memory", health_str::DOWN)
    };
    assert_eq!(
        optional_annotation(&still_broken),
        " (not loaded, fallback attempted)"
    );

    let optional_still_broken = VerifyRow {
        required: false,
        ..still_broken.clone()
    };
    assert_eq!(
        optional_annotation(&optional_still_broken),
        " (optional, not loaded, fallback attempted)"
    );
}

/// In-memory [`ServiceEnv`](super::super::service_bootstrap::ServiceEnv)
/// fake for [`apply_not_loaded_fallback`]'s own tests (#3849 code-critic
/// MEDIUM 2) — records `bootstrap_fallback` calls and simulates plist
/// presence, so these tests never touch launchd or the real
/// `~/Library/LaunchAgents`. `is_loaded`/`run_service_install` are unused
/// by this layer but required by the trait; stubbed to inert values.
struct FakeServiceEnv {
    present: bool,
    fail_fallback: bool,
    fallback_calls: std::cell::RefCell<Vec<String>>,
    /// #4470: when `true`, the port guard refuses this member.
    refuse_port: bool,
}

impl super::super::service_bootstrap::ServiceEnv for FakeServiceEnv {
    fn plist_present(&self, _binary: &str) -> bool {
        self.present
    }
    fn run_service_install(
        &self,
        _binary: &str,
        _exe_path: Option<&std::path::Path>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    fn is_loaded(&self, _binary: &str) -> bool {
        false
    }
    fn enable(&self, binary: &str) -> anyhow::Result<()> {
        anyhow::bail!("verify_tail never enables ({binary})")
    }
    fn bootstrap_fallback(&self, binary: &str) -> anyhow::Result<()> {
        self.fallback_calls.borrow_mut().push(binary.to_owned());
        if self.fail_fallback {
            anyhow::bail!("simulated fallback failure");
        }
        Ok(())
    }
    fn port_guard(&self, _binary: &str) -> Result<(), String> {
        if self.refuse_port {
            Err("port 7878 is held by pid 9931, which launchd does not supervise".to_owned())
        } else {
            Ok(())
        }
    }
    // #6290: no member this fake is driven with is retired, so the eviction is
    // a no-op here. The behaviour has its own coverage in
    // `service_bootstrap_tests::retired_review_has_no_service_install`.
    fn evict_retired(&self, _binary: &str) -> Vec<trusty_common::launchd_labels::LabelEviction> {
        Vec::new()
    }
}

/// Why: THE #3849 code-critic MEDIUM 2 core coverage gap — scenario (a):
/// `NotLoaded` + plist present, fallback SUCCEEDS. Must re-poll (not a
/// single instant probe — MEDIUM 1) until healthy, then clear
/// `down_state` back to `None` so the row (and the exit code) reflect the
/// repair. Asserting `waits > 0` is what proves the bounded POLL
/// machinery ran, not a single instant re-probe.
/// What: a probe sequence [down, down, healthy] must resolve to
/// `HEALTHY`/`None`/`attempted: true`, with at least one recorded wait.
/// Test: This is the test.
#[test]
fn apply_not_loaded_fallback_heals_after_poll_when_fallback_succeeds() {
    let env = FakeServiceEnv {
        present: true,
        fail_fallback: false,
        fallback_calls: std::cell::RefCell::new(Vec::new()),
        refuse_port: false,
    };
    let responses = std::cell::RefCell::new(vec![
        health_str::HEALTHY.to_owned(),
        health_str::DOWN.to_owned(),
        health_str::DOWN.to_owned(),
    ]);
    let waits = std::cell::RefCell::new(0u32);
    let (health, down_state, attempted) = apply_not_loaded_fallback(
        &env,
        "trusty-memory",
        ManageStrategy::Launchd,
        Duration::from_secs(30),
        || responses.borrow_mut().pop().expect("probed too many times"),
        || *waits.borrow_mut() += 1,
        || panic!("classify must not be called once health is no longer down"),
    );
    assert_eq!(health, health_str::HEALTHY);
    assert_eq!(down_state, None);
    assert!(attempted);
    assert_eq!(env.fallback_calls.borrow().as_slice(), ["trusty-memory"]);
    assert!(
        *waits.borrow() > 0,
        "must poll (wait between probes), never a single instant re-probe"
    );
}

/// Why: THE #3849 code-critic MEDIUM 2 core coverage gap — scenario (b):
/// `NotLoaded` + plist present, but the fallback bootstrap ITSELF fails.
/// Must report `verify_bootstrapped: true` (it WAS attempted) while
/// `health`/`down_state` stay exactly `down`/`NotLoaded` — no poll, no
/// classify call, no false "healed" signal — so `verified`/the exit code
/// still reflects genuine failure.
/// What: asserts `health == "down"`, `down_state == Some(NotLoaded)`,
/// `attempted == true`, and that `probe`/`wait`/`classify` were never
/// invoked (they panic if called).
/// Test: This is the test.
#[test]
fn apply_not_loaded_fallback_reports_still_not_loaded_when_fallback_fails() {
    let env = FakeServiceEnv {
        present: true,
        fail_fallback: true,
        fallback_calls: std::cell::RefCell::new(Vec::new()),
        refuse_port: false,
    };
    let (health, down_state, attempted) = apply_not_loaded_fallback(
        &env,
        "trusty-review",
        ManageStrategy::Launchd,
        Duration::from_secs(30),
        || panic!("probe must not run when the fallback bootstrap itself failed"),
        || panic!("wait must not run when the fallback bootstrap itself failed"),
        || panic!("classify must not run when the fallback bootstrap itself failed"),
    );
    assert_eq!(health, health_str::DOWN);
    assert_eq!(down_state, Some(DownState::NotLoaded));
    assert!(
        attempted,
        "the fallback WAS attempted, even though it failed"
    );
}

/// Why: a `NotLoaded` diagnosis with NO plist on disk at all is a genuine
/// "never installed" state `launchctl bootstrap` cannot repair (nothing
/// to load) — must be a true no-op: `verify_bootstrapped: false`, health/
/// down_state untouched, and neither the fallback nor probe/wait/classify
/// ever invoked.
/// What: `present: false` yields `attempted: false` and zero side effects.
/// Test: This is the test.
#[test]
fn apply_not_loaded_fallback_noop_when_no_plist() {
    let env = FakeServiceEnv {
        present: false,
        fail_fallback: false,
        fallback_calls: std::cell::RefCell::new(Vec::new()),
        refuse_port: false,
    };
    let (health, down_state, attempted) = apply_not_loaded_fallback(
        &env,
        "trusty-console",
        ManageStrategy::Launchd,
        Duration::from_secs(30),
        || panic!("probe must not run when there is no plist to bootstrap"),
        || panic!("wait must not run when there is no plist to bootstrap"),
        || panic!("classify must not run when there is no plist to bootstrap"),
    );
    assert_eq!(health, health_str::DOWN);
    assert_eq!(down_state, Some(DownState::NotLoaded));
    assert!(!attempted);
    assert!(env.fallback_calls.borrow().is_empty());
}

/// Why: THE #3849 code-critic MEDIUM 1 edge case — an exhausted
/// `remaining_budget` at the moment the fallback succeeds must still
/// re-probe (never just trust the fallback's exit code), but as a SINGLE
/// instant probe rather than an unbounded/over-budget poll.
/// What: `remaining_budget: Duration::ZERO` with a probe that reports
/// healthy immediately still resolves `HEALTHY`/`None`, but `wait` is
/// never called.
/// Test: This is the test.
#[test]
fn apply_not_loaded_fallback_uses_instant_probe_when_budget_exhausted() {
    let env = FakeServiceEnv {
        present: true,
        fail_fallback: false,
        fallback_calls: std::cell::RefCell::new(Vec::new()),
        refuse_port: false,
    };
    let waits = std::cell::RefCell::new(0u32);
    let (health, down_state, attempted) = apply_not_loaded_fallback(
        &env,
        "trusty-memory",
        ManageStrategy::Launchd,
        Duration::ZERO,
        || health_str::HEALTHY.to_owned(),
        || *waits.borrow_mut() += 1,
        || panic!("classify must not run once the instant probe reports healthy"),
    );
    assert_eq!(health, health_str::HEALTHY);
    assert_eq!(down_state, None);
    assert!(attempted);
    assert_eq!(
        *waits.borrow(),
        0,
        "an exhausted budget must use a single instant probe, never wait/poll"
    );
}

/// Why (#4470): `attempt_verify_fallback` is the THIRD site in this crate that
/// issues a `launchctl bootstrap`, and #3841's lesson is that a guard applied
/// to only some branches leaves exactly the damaged machines on an ungated one.
/// A bootstrap into a port a foreign process already owns exits 0 and reports a
/// repair that did not happen.
///
/// This test fails if the guard is removed from that function: without it the
/// fallback runs, `fallback_calls` records `trusty-memory`, and the return value
/// becomes `Some(true)` instead of `None`.
///
/// What: with the plist present but the port held by an unsupervised process,
/// asserts nothing was attempted and no bootstrap was issued.
/// Test: This is the test.
#[test]
fn attempt_verify_fallback_refuses_on_foreign_port() {
    let env = FakeServiceEnv {
        present: true,
        fail_fallback: false,
        fallback_calls: std::cell::RefCell::new(Vec::new()),
        refuse_port: true,
    };
    assert_eq!(
        attempt_verify_fallback(&env, "trusty-memory"),
        None,
        "a refused port guard must report NOTHING attempted"
    );
    assert!(
        env.fallback_calls.borrow().is_empty(),
        "a refusal must not issue a `launchctl bootstrap`"
    );
}

/// Why: THE #3833 safety property — polling must terminate the instant
/// health stops being `down`, without over-waiting or under-waiting.
/// What: a probe sequence [down, down, healthy] must return after
/// exactly 3 attempts with 2 waits.
/// Test: This is the test.
#[test]
fn poll_until_not_down_stops_when_healthy() {
    let responses = std::cell::RefCell::new(vec![
        health_str::HEALTHY.to_owned(),
        health_str::DOWN.to_owned(),
        health_str::DOWN.to_owned(),
    ]);
    let waits = std::cell::RefCell::new(0u32);
    let (health, attempts) = poll_until_not_down(
        || {
            responses
                .borrow_mut()
                .pop()
                .expect("probe called too many times")
        },
        || *waits.borrow_mut() += 1,
        10,
    );
    assert_eq!(health, health_str::HEALTHY);
    assert_eq!(attempts, 3);
    assert_eq!(*waits.borrow(), 2, "must wait exactly twice, not 3 times");
}

/// Why: against a genuinely dead daemon, the poll must still terminate —
/// never block `tctl install` forever.
/// What: a probe that always returns `down` must stop at exactly
/// `max_attempts`, waiting `max_attempts - 1` times (never after the
/// final attempt).
/// Test: This is the test.
#[test]
fn poll_until_not_down_stops_at_max_attempts() {
    let waits = std::cell::RefCell::new(0u32);
    let (health, attempts) = poll_until_not_down(
        || health_str::DOWN.to_owned(),
        || *waits.borrow_mut() += 1,
        4,
    );
    assert_eq!(health, health_str::DOWN);
    assert_eq!(attempts, 4);
    assert_eq!(
        *waits.borrow(),
        3,
        "must not wait after the final (4th) attempt"
    );
}

/// Why: the common case — a daemon that is already healthy by the time
/// the retry fires — must return immediately with zero waits, not
/// needlessly sleep once.
/// What: a probe that is healthy on the first call triggers no wait.
/// Test: This is the test.
#[test]
fn poll_until_not_down_first_attempt_needs_no_wait() {
    let waits = std::cell::RefCell::new(0u32);
    let (health, attempts) = poll_until_not_down(
        || health_str::HEALTHY.to_owned(),
        || *waits.borrow_mut() += 1,
        10,
    );
    assert_eq!(health, health_str::HEALTHY);
    assert_eq!(attempts, 1);
    assert_eq!(*waits.borrow(), 0);
}

/// Why: #3836 MEDIUM fix — with a generous remaining budget, a member
/// must still get its full [`POLL_MAX_ATTEMPTS`] ceiling, never MORE.
/// What: a large `remaining` (e.g. the full aggregate budget) clamps to
/// exactly `POLL_MAX_ATTEMPTS`.
/// Test: This is the test.
#[test]
fn bounded_attempts_clamped_to_max() {
    assert_eq!(bounded_attempts(AGGREGATE_POLL_BUDGET), POLL_MAX_ATTEMPTS);
    assert_eq!(
        bounded_attempts(Duration::from_secs(3600)),
        POLL_MAX_ATTEMPTS
    );
}

/// Why: THE #3836 core safety property — a member turn late in the fold,
/// with little aggregate budget left, must get proportionally FEWER
/// attempts, not the full schedule (which is what let a single member
/// blow through the aggregate cap).
/// What: a small remaining budget yields fewer than `POLL_MAX_ATTEMPTS`
/// attempts, and a larger remaining budget yields a value in between.
/// Test: This is the test.
#[test]
fn bounded_attempts_shrinks_with_small_budget() {
    // 12s remaining / 5s interval -> 1 + 2 = 3 attempts.
    assert_eq!(bounded_attempts(Duration::from_secs(12)), 3);
    // 30s remaining -> 1 + 6 = 7 attempts, strictly between 1 and the max.
    let mid = bounded_attempts(Duration::from_secs(30));
    assert!(
        mid > 1 && mid < POLL_MAX_ATTEMPTS,
        "expected a value strictly between 1 and {POLL_MAX_ATTEMPTS}, got {mid}"
    );
}

/// Why: even a sliver of remaining budget must still attempt AT LEAST
/// one probe — never zero (a zero-attempt poll makes no sense; an
/// entirely exhausted budget is handled as its own separate case by
/// `verify_one`, not by this function receiving a zero `remaining`).
/// What: a 1-second remaining budget still yields `1`.
/// Test: This is the test.
#[test]
fn bounded_attempts_at_least_one() {
    assert_eq!(bounded_attempts(Duration::from_secs(1)), 1);
}

/// Why: #3836 — the "budget exhausted" summary note must fire iff ANY
/// member's poll was skipped for that reason, and must NOT fire on an
/// all-clear report (avoids alarming an operator over nothing).
/// What: exercises both the empty/all-false case and a mixed case.
/// Test: This is the test.
#[test]
fn any_budget_exhausted_detects_any_row() {
    assert!(!any_budget_exhausted(&[]));
    assert!(!any_budget_exhausted(&[row("trusty-search", "healthy")]));

    let exhausted = VerifyRow {
        budget_exhausted: true,
        ..row("trusty-memory", health_str::DOWN)
    };
    assert!(any_budget_exhausted(&[
        row("trusty-search", "healthy"),
        exhausted
    ]));
}

/// Why: #10320 — `sudo tctl install` must not leave a root-owned `.mcp.json`.
/// What: runs the tail's project stages with uid 0 against a temp project dir
/// and asserts no `.mcp.json` appears and the skip keeps `ensure_ok = true`.
#[test]
fn root_install_tail_writes_no_mcp_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ok = project_stages(Some(0), dir.path(), None);
    assert!(
        !dir.path().join(".mcp.json").exists(),
        "uid 0 wrote .mcp.json from the install tail"
    );
    assert!(ok.ok, "the root skip must not change the install verdict");
}

/// Selected members for the #12485 tests: two launchd daemons and a non-daemon.
fn mixed_selection() -> Vec<StableMember> {
    let tool = StableMember {
        daemon: false,
        manage: ManageStrategy::None,
        ..launchd_member("trusty-review")
    };
    vec![
        launchd_member("trusty-search"),
        launchd_member("trusty-memory"),
        tool,
    ]
}

/// REGRESSION (#12485): `--no-service` verifies binaries and versions only.
///
/// Why: on a remote Linux host the tail polled ~60s for daemons the flag never started, then
/// started them through its probes, and ended NOT VERIFIED with exit 2.
/// What: with services disabled, neither the project stages nor any per-daemon
/// verify (probe, kickstart, poll, fallback) runs, the report verifies, and it
/// names the skipped daemons and the command that starts them.
/// Test: This is the test.
#[test]
fn no_service_verify_probes_no_daemon_12485() {
    let stages = std::cell::Cell::new(0u32);
    let kick = FakeKickstarter::default();
    let report = run_verify_tail_with(
        &mixed_selection(),
        false,
        || {
            stages.set(stages.get() + 1);
            true
        },
        |m, _| {
            kick.kickstart(&m.binary);
            row(&m.crate_name, health_str::DOWN)
        },
    );
    assert_eq!(stages.get(), 0, "--no-service ran the project stages");
    assert!(
        kick.calls.borrow().is_empty(),
        "--no-service reached a daemon: {:?}",
        kick.calls.borrow()
    );
    assert!(report.verified, "the opt-out must not read as NOT VERIFIED");
    assert!(report.members.is_empty());
    let skipped = report
        .services_skipped
        .expect("skipped checks are reported");
    assert_eq!(skipped.daemons, ["trusty-search", "trusty-memory"]);
    assert_eq!(skipped.run, START_THEN_CHECK);
    assert!(skipped.then.contains("`tctl ensure`"), "{}", skipped.then);
}

/// Why (#12485): the opt-out branch must not swallow the default path.
/// What: with services enabled, the stages run once and every daemon member is
/// verified; a down daemon still fails the verdict.
/// Test: This is the test.
#[test]
fn service_verify_still_probes_every_daemon_12485() {
    let stages = std::cell::Cell::new(0u32);
    let mut verified = Vec::new();
    let report = run_verify_tail_with(
        &mixed_selection(),
        true,
        || {
            stages.set(stages.get() + 1);
            true
        },
        |m, _| {
            verified.push(m.crate_name.clone());
            row(&m.crate_name, health_str::DOWN)
        },
    );
    assert_eq!(stages.get(), 1);
    assert_eq!(verified, ["trusty-search", "trusty-memory"]);
    assert!(
        !report.verified,
        "a down daemon still fails with services on"
    );
    assert!(report.services_skipped.is_none());
}
