//! Post-install verify tail: `ensure` + health, with the #2498 kickstart retry
//! (#2560) and the #3833 poll-until-ready wait.
//!
//! Why: `tctl install` placed binaries (and, when enabled, bootstrapped launchd
//! services) but never confirmed the stack actually came up — an operator
//! following the `curl | sh` one-liner had no automated signal that a daemon
//! silently stayed down (the exact "looks installed, actually broken" failure
//! class #2557 / #2498 exist because of). This module runs immediately after
//! `install_all` (skipped entirely by `--no-verify`) and its result is folded
//! into the SAME `super::install::InstallReport` so the exit code CI/automation
//! gates on already reflects it.
//!
//! What: [`run_verify_tail`]:
//! 1. Runs the `.mcp.json` patch + trusty-search index / trusty-memory palace
//!    registration — the same logic `tctl ensure` runs (reused directly via
//!    [`super::ensure::mcp_patch`] / [`super::ensure::project_setup`], not
//!    reimplemented; only the CLI-level render is skipped so `--json` install
//!    output stays a single JSON object). Skipped with a warning when run as
//!    root (#10320), so no root-owned project files are written.
//! 2. Probes health for every selected daemon member.
//! 3. For any CONFIRMED-down LAUNCHD daemon (the #2498 failure signature:
//!    `launchctl bootstrap` succeeds but `RunAtLoad` doesn't fire), issues one
//!    `launchctl kickstart -k gui/<uid>/<label>` and then, instead of a single
//!    instant re-probe (#3833 — this raced trusty-search's first-boot
//!    embedding-model download and reported a false `NOT VERIFIED`),
//!    [`poll_until_not_down`] re-probes on a bounded ~60s schedule so a
//!    slow-but-healthy daemon is given real wall-clock time to come up before
//!    the verdict is finalised.
//!    "Confirmed" is load-bearing (#4246): the kickstart fires only on
//!    [`ProbeOutcome::is_confirmed_down`] — a TCP refusal or a timeout — never on
//!    a schema/envelope problem. Before that gate, `tctl install` hard-restarted
//!    every healthy daemon on every run, because the probe shelled out to a
//!    `health --json` verb no daemon implements and read the failure as `down`.
//! 4. A member still `down` after that wait is classified into one of three
//!    distinct end states via `super::verify_launchd_state::classify_down_state`
//!    — [`DownState::NotLoaded`], [`DownState::Crashed`], or
//!    [`DownState::StillStarting`] — instead of a uniform, underspecified
//!    `down` (#3833; the diagnosis machinery itself lives in the sibling
//!    `verify_launchd_state` module, shared with `service_bootstrap`'s #3836
//!    defensive-fallback check).
//! 5. (#3841 belt-and-braces, second layer) A member classified
//!    [`DownState::NotLoaded`] whose plist is present on disk gets ONE more
//!    repair attempt here — `apply_not_loaded_fallback` calls the exact same
//!    `ServiceEnv::bootstrap_fallback` primitive
//!    `service_bootstrap::bootstrap_one`'s install-time postcondition uses
//!    (via `attempt_verify_fallback`), and on success re-probes through the
//!    SAME [`poll_until_not_down`]/[`bounded_attempts`] machinery the #2498
//!    kickstart retry uses (#3849 code-critic MEDIUM 1 fix — a single instant
//!    re-probe here would race a just-repaired but slow-starting daemon
//!    exactly like the #3833 kickstart race did) — bounded by whatever of
//!    `remaining_budget` the member's earlier kickstart poll (if any) hasn't
//!    already spent. This exists so that even a FUTURE skip-path regression
//!    in the install-time layer (or a member the install-time bootstrap never
//!    touched this run, e.g. `--no-service`) still self-heals at verify time
//!    instead of silently reporting `NOT VERIFIED`.
//!
//! Because `run_verify_tail` folds [`verify_one`] SEQUENTIALLY over every
//! selected daemon member, and each member's poll wait can run up to
//! [`POLL_MAX_ATTEMPTS`] * [`POLL_INTERVAL`] (~55s), an aggregate
//! [`AGGREGATE_POLL_BUDGET`] (#3836 MEDIUM fix) caps the TOTAL time spent
//! polling across ALL members (~120s) — without it, five simultaneously-stuck
//! daemons would stall `tctl install` for ~4-5 minutes, exactly when a fast,
//! actionable signal matters most. Once the aggregate budget is exhausted,
//! remaining members skip their poll wait entirely (an instant probe only)
//! and their row is flagged `budget_exhausted` — surfaced as one summary note
//! in [`print_human`], not repeated per row.
//!
//! [`print_human`] renders the final green/red pass/fail summary — the last
//! thing the installer prints. Because the health used to build the report is
//! already the POST-wait value, the exit code CI/automation gates on
//! (`super::install::InstallReport`, folded from `verified`) reflects the
//! final state, not the instant-after-kickstart snapshot.
//!
//! Test: the pure decision pieces (`needs_kickstart`, `poll_until_not_down`,
//! `bounded_attempts`, the report's `verified` derivation) are unit-tested
//! here; `verify_launchd_state`'s own module doc covers its
//! `classify_down_state_from_entry`/`parse_launchd_list_text` tests. The
//! `ensure` phase and the `launchctl` subprocess calls are side-effecting and
//! validated manually.

use std::time::{Duration, Instant};

use serde::Serialize;

use super::ensure::report::StageOutcome;
use super::probe::{health_str, probe_member_health};
use super::probe_http::ProbeOutcome;
use super::stable_set::{ManageStrategy, StableMember};
use super::verify_launchd_state::{classify_down_state, DownState};

/// Per-member poll interval — how long [`poll_until_not_down`] sleeps between
/// re-probes (#3833).
///
/// Why: trusty-search downloads embedding models on first boot and can take
/// tens of seconds; a single instant re-probe (the pre-#3833 behaviour) raced
/// that window.
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Per-member cap on probe attempts (one immediately, then one every
/// [`POLL_INTERVAL`]) when the AGGREGATE budget allows it in full — `12`
/// attempts spread over 11 intervals is ~55s, within the ~30-60s per-member
/// budget this crate's issue/CHANGELOG describe. [`bounded_attempts`] may
/// return fewer when the aggregate budget is running low (#3836).
const POLL_MAX_ATTEMPTS: u32 = 12;

/// Aggregate wall-clock budget for the ENTIRE poll-wait phase across ALL
/// members in one `run_verify_tail` call (#3836 MEDIUM fix).
///
/// Why: `verify_one`'s per-member poll (up to [`POLL_MAX_ATTEMPTS`] *
/// [`POLL_INTERVAL`] ≈ 55s) folds SEQUENTIALLY over up to five launchd
/// members in `run_verify_tail` — with every member simultaneously stuck,
/// that is a ~4-5 minute worst-case stall, exactly when multiple daemons
/// failing to start is the scenario an operator most needs a fast,
/// actionable signal for. Capping the AGGREGATE budget (not just the
/// per-member one) bounds the worst case while still giving a single
/// genuinely slow-but-healthy daemon its full per-member window when it's
/// the only one stuck.
const AGGREGATE_POLL_BUDGET: Duration = Duration::from_secs(120);

/// One member's verify-tail outcome.
///
/// Why: a typed row keeps the `--json` output stable + testable.
/// What: `member` crate name; `health` the (possibly kickstart-retried, POST
/// wait) health verdict string; `kickstarted` whether a #2498 kickstart retry
/// was attempted for this member; `required` (graceful-degrade, demo-critical
/// fix) mirrors `StableMember::required` and gates whether a down/not-installed
/// verdict for this member may fail the overall `verified` verdict;
/// `down_state` (#3833) is `Some` iff `health` is still `down` for a LAUNCHD
/// member after the wait, classifying WHY; `budget_exhausted` (#3836) is
/// `true` iff this member needed a poll wait but the AGGREGATE poll budget
/// had already run out, so NO poll was attempted for it (only the instant
/// probe); `verify_bootstrapped` (#3841) is `true` iff this row's `NotLoaded`
/// diagnosis triggered the verify tail's own second-layer bootstrap-fallback
/// attempt (regardless of whether that attempt succeeded — `down_state`/
/// `health` reflect the outcome).
/// Test: `tests::report_serialises`.
#[derive(Clone, Debug, Serialize)]
pub struct VerifyRow {
    /// Crate name.
    pub member: String,
    /// Health verdict after any kickstart retry + poll wait + (#3841) verify-
    /// tail bootstrap fallback.
    pub health: String,
    /// Whether a `launchctl kickstart -k` retry was attempted (#2498).
    pub kickstarted: bool,
    /// Whether this member is REQUIRED for the overall `verified` verdict.
    pub required: bool,
    /// #10042: selected only through a soft edge (an event producer's bus,
    /// `StableMember::soft`). Never gates the verdict.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub soft: bool,
    /// Whether the AGGREGATE poll budget ([`AGGREGATE_POLL_BUDGET`]) was
    /// already exhausted by the time this member needed a poll wait, so it
    /// was skipped (#3836).
    pub budget_exhausted: bool,
    /// Why a LAUNCHD member is still `down` after the poll wait (and, when
    /// applicable, the #3841 verify-tail fallback), when it is (#3833).
    /// `None` for a healthy/stale/unknown/not_installed member, or a
    /// non-LAUNCHD member.
    pub down_state: Option<DownState>,
    /// Whether `attempt_verify_fallback` was invoked for this member
    /// (#3841 — the verify tail's own second-layer repair for a `NotLoaded`
    /// diagnosis, independent of `service_bootstrap`'s install-time
    /// postcondition).
    pub verify_bootstrapped: bool,
    /// #12875: why this row's verdict does not count on this host — a
    /// launchd-only start path off macOS, or a probe skipped while a member it
    /// needs to start is down. `None` for every row whose verdict counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_applicable: Option<String>,
}

/// The aggregate verify-tail report (#2560).
///
/// Why: `--json` consumers need the ensure + health verdict as one object,
/// nested inside `super::install::InstallReport`.
/// What: `ensure_ok` — whether the `.mcp.json` patch and project-setup stages
/// all succeeded; `members` — per-daemon health rows; `verified` — the overall
/// verdict this module derives (see [`VerifyTailReport::build`]).
/// Test: `tests::verified_requires_ensure_and_health`.
#[derive(Clone, Debug, Serialize)]
pub struct VerifyTailReport {
    /// Fixed command tag for JSON consumers.
    pub command: &'static str,
    /// Whether the `.mcp.json` patch + project-setup stages all succeeded or
    /// were skipped; `ensure_skipped` names the skipped ones.
    pub ensure_ok: bool,
    /// #13727: the ensure stages that did not run, each with its reason.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ensure_skipped: Vec<StageOutcome>,
    /// #13454: the `.mcp.json` patch refused because the folder could not be
    /// examined, with the reason; `ensure_ok` is then `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ensure_refused: Option<StageOutcome>,
    /// Per-daemon-member verify rows.
    pub members: Vec<VerifyRow>,
    /// Overall verdict: `ensure_ok` AND every GATING member
    /// healthy/stale/unknown (never `down`/`not_installed`).
    ///
    /// The gating set is the REQUIRED rows when there are any — an OPTIONAL
    /// member never fails the run then (graceful-degrade, demo-critical fix) —
    /// and EVERY row when there are none (#5806, see [`VerifyTailReport::build`]).
    pub verified: bool,
    /// #12485: `Some` when `--no-service` opted out, so no daemon was probed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub services_skipped: Option<ServicesSkipped>,
}

/// What the install tail's ensure pass reports back (#13727).
///
/// What: `ok` is the ensure report's `all_ok`; `skipped` the stages that did
/// not run; `refused` the `.mcp.json` patch when the folder could not be examined
/// (#13454). A bare `bool` converts to that verdict with neither.
/// Test: `install::no_project_tests::no_project_folder_installs_with_exit_0_and_names_the_skip_13727`.
#[derive(Debug)]
pub(super) struct EnsureTail {
    ok: bool,
    skipped: Vec<StageOutcome>,
    refused: Option<StageOutcome>,
}

impl From<bool> for EnsureTail {
    fn from(ok: bool) -> Self {
        Self {
            ok,
            skipped: Vec::new(),
            refused: None,
        }
    }
}

/// The daemon checks `--no-service` skipped, and how to run them (#12485).
///
/// Why: the opt-out is a choice, not a failure; the report says what it did
/// not check instead of reading the never-started daemons as `down`.
/// What: the selected daemon members and the command that starts them.
/// Test: `tests::no_service_verify_probes_no_daemon_12485`.
#[derive(Clone, Debug, Serialize)]
pub struct ServicesSkipped {
    /// Why the checks were skipped.
    pub reason: &'static str,
    /// Crate names of the selected daemon members that were not checked.
    pub daemons: Vec<String>,
    /// The command that starts and checks them.
    pub run: &'static str,
    /// The follow-up that patches `.mcp.json` and registers the project.
    pub then: &'static str,
}

/// The command [`ServicesSkipped::run`] names (#12485).
pub const START_THEN_CHECK: &str = "tctl start && tctl status";

/// The follow-up step `--no-service` also skipped (#12485).
///
/// `tctl ensure` patches `.mcp.json` and registers the index and palace
/// (`commands/ensure/mod.rs`); `tctl start` and `tctl status` do neither.
pub const THEN_ENSURE: &str = "then `tctl ensure` to patch .mcp.json and register the project";

impl VerifyTailReport {
    /// Build a report and derive the overall `verified` verdict.
    ///
    /// Why: one place derives the verdict so the JSON and the folded
    /// `InstallReport.all_ok` can never disagree.
    /// What: `verified = ensure_ok AND no REQUIRED member is
    /// `down`/`not_installed`` (an OPTIONAL member's health never fails this
    /// — demo-critical fix). A `stale` or `unknown` member does NOT fail
    /// verification — mirrors `stack::health::HealthReport`'s DEGRADE policy
    /// exactly (an under-the-version-floor daemon is still up; a member with no
    /// probeable transport is not a verified gap). #4847 gave `stack health` a
    /// third `undetermined` verdict ABOVE that degrade policy; this verdict is
    /// binary, so it mirrors the degrade half only and still tolerates
    /// `unknown`.
    ///
    /// #4925: trusty-mpm is no longer an example of the `unknown` tolerance. It
    /// is probed over HTTP now, so a stopped mpm arrives here as `down` and — it
    /// being `required: true` — FAILS verification. That is the accepted policy
    /// consequence, not an oversight: the tolerance is for members whose health
    /// genuinely cannot be determined, and mpm's can.
    /// #5806: the gating set now comes from
    /// [`crate::commands::stable_set::required_gate`], the same rule
    /// `InstallReport::build` reads. `filter(required).all(…)` over zero
    /// required rows is vacuously `true`, so `verified` collapsed to
    /// `ensure_ok` for any selection whose daemons are all OPTIONAL —
    /// `tctl install trusty-analyze trusty-console` reported VERIFIED with both
    /// daemons `down`. Same shape as the `all_ok` fail-open, one file over.
    ///
    /// ZERO rows still means `verified = ensure_ok`, and that is not the same
    /// bug. `run_verify_tail` filters to `m.daemon`, so an empty row list means
    /// the selection contains no daemon — `tctl install tga` — and there is
    /// genuinely no health to gate on. A non-daemon's install verdict is
    /// `InstallReport::all_ok`'s job, and that one does treat empty as failure.
    ///
    /// #12875: a row carrying `not_applicable` passes; only `verify_one_with`
    /// sets it, and only for the cases `super::not_applicable` names.
    ///
    /// Test: `tests::verified_requires_ensure_and_health`,
    /// `tests::verify_one_off_macos_excuses_a_refused_launchd_daemon_12875`,
    /// `tests::verified_tolerates_stale_and_unknown`,
    /// `tests::verified_ignores_optional_down_member`,
    /// `tests::required_mpm_reporting_down_fails_verification`,
    /// `tests::all_optional_daemon_selection_does_not_fail_open`,
    /// `tests::no_daemon_rows_still_defers_to_ensure_ok`.
    fn build(ensure: impl Into<EnsureTail>, members: Vec<VerifyRow>) -> Self {
        let ensure = ensure.into();
        // #10042: a producer's soft bus never gates verification.
        let health_ok = crate::commands::stable_set::required_gate(
            &members,
            |m| m.required,
            |m| m.soft,
            // #12875: a row this host cannot check does not count.
            |m| {
                m.not_applicable.is_some()
                    || (m.health != health_str::DOWN && m.health != health_str::NOT_INSTALLED)
            },
        );
        Self {
            command: "install.verify",
            ensure_ok: ensure.ok,
            verified: ensure.ok && health_ok,
            ensure_skipped: ensure.skipped,
            ensure_refused: ensure.refused,
            members,
            services_skipped: None,
        }
    }

    /// The `--no-service` report: no daemon row, verified (#12485).
    ///
    /// Why: binaries and versions are checked by the install's own health
    /// gate and the deployment audit, which still fail the run; the daemons
    /// were never started, so there is no health to gate on.
    /// What: `ensure_ok` and `verified` true, no rows, and a
    /// [`ServicesSkipped`] naming every daemon member of `selected`.
    /// Test: `tests::no_service_verify_probes_no_daemon_12485`,
    /// `install_tests::no_service_verify_keeps_a_failed_install_non_zero_12485`.
    pub(crate) fn services_skipped(selected: &[StableMember]) -> Self {
        Self {
            command: "install.verify",
            ensure_ok: true,
            ensure_skipped: Vec::new(),
            ensure_refused: None,
            members: Vec::new(),
            verified: true,
            services_skipped: Some(ServicesSkipped {
                reason: "--no-service / TCTL_NO_SERVICE_BOOTSTRAP",
                daemons: selected
                    .iter()
                    .filter(|m| m.daemon)
                    .map(|m| m.crate_name.clone())
                    .collect(),
                run: START_THEN_CHECK,
                then: THEN_ENSURE,
            }),
        }
    }
}

/// Whether a member's probe outcome warrants a #2498 kickstart retry.
///
/// Why: only a `down` LAUNCHD daemon is the #2498 failure signature
/// (`launchctl bootstrap` succeeded, `RunAtLoad` never fired); a `not_installed`
/// member, or any non-launchd member, must never trigger a kickstart attempt.
///
/// #4925: the `manage == Launchd` half of this predicate is now LOAD-BEARING FOR
/// A LIVE CODE PATH rather than a hypothetical. `probe_member_health` used to
/// return `Unprobeable` for trusty-mpm, so no `OwnVerb` member could ever reach
/// `is_confirmed_down()` and the strategy check was belt-and-braces. mpm is now
/// probed over HTTP, so a genuinely-stopped mpm DOES produce `Refused`, and this
/// check is the only thing standing between that and
/// `launchctl kickstart -k gui/<uid>/com.trusty.mpm` — a label that does not
/// exist (mpm is process-managed via its own `start`/`stop` verbs; the
/// `com.trusty.mpm.supervisor` job is a different job). Do not relax it.
///
/// #4246: this predicate was never wrong — `probe_member_health` MANUFACTURED
/// the `down` it fired on, by shelling out to a `health --json` verb no daemon
/// implements. So the input changed from a flat string to a typed
/// [`ProbeOutcome`], and the condition from "reads down" to
/// [`ProbeOutcome::is_confirmed_down`]: `Refused` or `Timeout`, i.e. a
/// TRANSPORT-level observation that nothing accepted the connection or nothing
/// answered in time. A schema mismatch, an unusable body, or a squatter on a
/// documented port all mean *something* answered, so restarting is a guess — and
/// `kickstart -k` is not a polite restart: it SIGTERMs and SIGKILLs at the
/// `ExitTimeOut` boundary. #4393 raised that boundary — the shared plist
/// renderer now declares 60s where it previously emitted no key at all and
/// launchd applied its measured 5s default — so a restart no longer lands
/// inside trusty-search's 30s-per-index flush floor. The gate stands anyway: a
/// restart nobody asked for still costs a warm-boot. It is only expressible now
/// that the
/// transport is HTTP: a subprocess probe cannot produce a `Refused`.
///
/// The mirror property matters just as much: a genuinely dead daemon still
/// yields `Refused`, so the #2498 repair path is preserved rather than deleted.
/// What: `true` iff `outcome.is_confirmed_down()` AND `manage == Launchd`.
/// Test: `tests::needs_kickstart_only_for_confirmed_down_launchd`,
/// `tests::needs_kickstart_never_fires_on_a_schema_problem`.
pub fn needs_kickstart(outcome: &ProbeOutcome, manage: ManageStrategy) -> bool {
    outcome.is_confirmed_down() && manage == ManageStrategy::Launchd
}

/// The destructive repair [`verify_one`] may perform, behind a seam (#4246).
///
/// Why: `verify_one` was untestable in the direction that mattered. The existing
/// `needs_kickstart_only_for_down_launchd` test passed the whole time the bug was
/// live, because it fed the predicate a hand-typed `"down"` — nothing exercised
/// the real probe and the real decision together, so nothing could catch
/// `probe_member_health` manufacturing that `down`. Injecting the kickstart lets
/// `tests::verify_one_does_not_kickstart_a_healthy_launchd_daemon` run the REAL
/// probe against a stubbed healthy daemon and then assert ZERO restarts — the
/// only shape of test that closes the loop. Mirrors the `ServiceEnv` seam already
/// in this file (see `apply_not_loaded_fallback`, tested against
/// `tests::FakeServiceEnv`).
/// What: one operation — force-start a member's launchd job — returning whether
/// it succeeded.
/// Test: [`RealKickstarter`] is side-effecting; the decision that calls it is
/// covered against `tests::FakeKickstarter`.
pub trait Kickstarter {
    /// Force-start `binary`'s launchd job, returning whether the command
    /// succeeded. A `false` does NOT by itself mean the daemon is unreachable —
    /// see [`kickstart`].
    fn kickstart(&self, binary: &str) -> bool;
}

/// The production [`Kickstarter`] — the only thing that runs real `launchctl`.
///
/// Why: keeps `launchctl kickstart -k` reachable from exactly one place, so a
/// test can never invoke it by forgetting to pass a fake.
/// What: delegates to [`kickstart`].
/// Test: side-effecting; not invoked in the test suite.
pub struct RealKickstarter;

impl Kickstarter for RealKickstarter {
    fn kickstart(&self, binary: &str) -> bool {
        kickstart(binary)
    }
}

/// Run `launchctl kickstart -k gui/<uid>/<label>` for a member (macOS only).
///
/// Why: the #2498 recovery step — `launchctl bootstrap` can report success
/// while `RunAtLoad` never actually fires; `kickstart -k` force-starts the job.
/// What: resolves the uid + launchd label, spawns the command, returns whether
/// it exited successfully. On non-macOS, always returns `false` (no-op). A
/// `false` return does not by itself mean the daemon is unreachable — see
/// [`poll_until_not_down`], which is run regardless (#3833): a kickstart on a
/// label that IS loaded but slow to accept the force-start can transiently
/// fail here while the daemon still comes up moments later, and a kickstart
/// on a label that was NEVER bootstrapped fails outright (there is nothing to
/// force-start) — [`classify_down_state`] is what actually distinguishes
/// those cases in the final report, not this return value.
/// Test: side-effecting; not invoked in the test suite.
#[cfg(target_os = "macos")]
fn kickstart(binary: &str) -> bool {
    let uid = super::plist_bootstrap::resolve_uid();
    let label = super::plist_label::plist_label_for(binary);
    std::process::Command::new("launchctl")
        .args(["kickstart", "-k", &format!("gui/{uid}/{label}")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn kickstart(_binary: &str) -> bool {
    false
}

/// Poll `probe` until it stops reporting `down`, sleeping via `wait` between
/// attempts, up to `max_attempts` total probes (#3833).
///
/// Why: a single instant re-probe right after `launchctl kickstart` races a
/// daemon's real startup time — trusty-search notably downloads embedding
/// models on first boot and can take tens of seconds. Replacing the instant
/// check with a bounded poll gives a slow-but-healthy daemon real wall-clock
/// time to come up before the verdict is finalised, while still terminating
/// (never blocking `tctl install` indefinitely) against a genuinely dead
/// daemon. Kept generic over `probe`/`wait` (rather than calling
/// `probe_member_health`/`std::thread::sleep` directly) so the state machine
/// is unit-testable with fakes and NEVER sleeps in the test suite.
///
/// # Preconditions
/// `max_attempts >= 1`.
/// # Postconditions
/// Returns after at most `max_attempts` calls to `probe`; the returned
/// `attempts` is in `1..=max_attempts`; `wait` is called exactly
/// `attempts - 1` times (never after the final attempt); the returned health
/// string is either not equal to `health_str::DOWN`, or `attempts ==
/// max_attempts`.
/// Test: `tests::poll_until_not_down_stops_when_healthy`,
/// `tests::poll_until_not_down_stops_at_max_attempts`,
/// `tests::poll_until_not_down_first_attempt_needs_no_wait`.
fn poll_until_not_down<F, W>(mut probe: F, mut wait: W, max_attempts: u32) -> (String, u32)
where
    F: FnMut() -> String,
    W: FnMut(),
{
    debug_assert!(max_attempts >= 1, "max_attempts must be at least 1");
    let mut attempts = 0u32;
    loop {
        let health = probe();
        attempts += 1;
        if health != health_str::DOWN || attempts >= max_attempts {
            return (health, attempts);
        }
        wait();
    }
}

/// Clamp the per-member poll attempt count to fit within a `remaining`
/// AGGREGATE budget (#3836 MEDIUM fix), never exceeding [`POLL_MAX_ATTEMPTS`].
///
/// Why: without this, one member's poll always runs its full
/// [`POLL_MAX_ATTEMPTS`] schedule regardless of how much of the
/// [`AGGREGATE_POLL_BUDGET`] earlier members already consumed — the LAST
/// member in a fold of several simultaneously-stuck daemons could still
/// overrun the aggregate budget by a full ~55s. Sizing this member's OWN
/// attempt count to what's actually left keeps the aggregate fold close to
/// its budget without needing a fully async/interruptible poll loop.
///
/// # Preconditions
/// `remaining` is nonzero — callers must special-case an already-exhausted
/// budget separately (skip the poll entirely; see [`verify_one`]).
/// # Postconditions
/// Returns a value in `1..=POLL_MAX_ATTEMPTS`.
/// Test: `tests::bounded_attempts_*`.
fn bounded_attempts(remaining: Duration) -> u32 {
    debug_assert!(!remaining.is_zero(), "remaining budget must be nonzero");
    let interval_secs = POLL_INTERVAL.as_secs().max(1);
    let by_budget = 1 + (remaining.as_secs() / interval_secs) as u32;
    by_budget.clamp(1, POLL_MAX_ATTEMPTS)
}

/// Attempt the installer's own launchd bootstrap fallback for a member the
/// verify tail has just diagnosed as [`DownState::NotLoaded`] (#3841
/// belt-and-braces, second layer).
///
/// Why: `service_bootstrap::bootstrap_one`'s postcondition check is the FIRST
/// line of defense against #3832's failure signature (a `service install`
/// that writes a plist without loading it), but it only runs during install,
/// on whichever code path THIS run's `install_all` loop actually took for the
/// member. A future regression in that skip-path handling — or a member
/// `--no-service` opted the install-time bootstrap out of entirely — would
/// otherwise leave the verify tail reporting a `NotLoaded` diagnosis with no
/// repair attempt at all. This is that second, independent attempt, reusing
/// the EXACT same [`super::service_bootstrap::ServiceEnv::bootstrap_fallback`]
/// primitive so the two layers can never disagree about how a label gets
/// force-loaded.
///
/// 🔴 (#3849 code-critic MEDIUM 2 fix) Takes `env: &dyn ServiceEnv` — never
/// hardcodes `RealServiceEnv` itself — mirroring `service_bootstrap::
/// bootstrap_one`'s own seam so this whole decision is unit-testable against
/// an in-memory fake, the same way `bootstrap_one`'s is. The real call site
/// ([`apply_not_loaded_fallback_real`]) is the only place that names
/// `RealServiceEnv`.
/// What: if the member's plist exists on disk (`ServiceEnv::plist_present`),
/// calls `ServiceEnv::bootstrap_fallback` and returns `Some(true)`/`Some(false)`
/// for whether it succeeded. Returns `None` (nothing attempted) when the
/// plist is not present at all — that is a genuine "never installed" state a
/// `launchctl bootstrap` cannot repair (there is no plist to load), not this
/// failure mode. Also returns `None` when the #4470 port guard refuses: this
/// is the THIRD site in the crate that issues a `launchctl bootstrap`, and
/// #3841's lesson is that a fix applied to only some branches leaves exactly
/// the damaged machines on an ungated one. A bootstrap into a port a foreign
/// process already owns would exit 0 and report a repair that did not happen,
/// so the refusal is surfaced on stderr and nothing is attempted.
/// Test: `tests::apply_not_loaded_fallback_*` (via `FakeServiceEnv`, composed
/// through [`apply_not_loaded_fallback`] below), and
/// `tests::attempt_verify_fallback_refuses_on_foreign_port`.
///
/// `#[cfg(any(test, target_os = "macos"))]`: the only PRODUCTION call site
/// ([`apply_not_loaded_fallback_real`]'s macOS branch) is itself macOS-only —
/// on a non-macOS build with `test` cfg off, nothing calls this function at
/// all, and an un-gated `fn` here would be flagged `dead_code` under `-D
/// warnings` (caught by Linux CI; mirrors the existing `kickstart` dual-cfg
/// pattern just above, generalised to also stay compiled for the test target
/// on every platform so `tests::apply_not_loaded_fallback_*` still run
/// cross-platform).
#[cfg(any(test, target_os = "macos"))]
fn attempt_verify_fallback(
    env: &dyn super::service_bootstrap::ServiceEnv,
    binary: &str,
) -> Option<bool> {
    if !env.plist_present(binary) {
        return None;
    }
    // #4470: never issue a bootstrap whose success would be a lie.
    if let Err(reason) = env.port_guard(binary) {
        eprintln!("{binary}: skipping the verify-tail bootstrap repair — {reason}");
        return None;
    }
    Some(env.bootstrap_fallback(binary).is_ok())
}

/// The complete #3841 second-layer repair: attempt the bootstrap fallback via
/// `env`, and on success, re-probe through the SAME bounded
/// [`poll_until_not_down`]/[`bounded_attempts`] machinery the #2498 kickstart
/// retry uses — never a single racy instant probe — before re-classifying.
///
/// Why: extracted as its own generic function (rather than inlined in
/// [`verify_one`]) so the WHOLE `NotLoaded -> fallback -> re-poll ->
/// re-classify` wiring is directly unit-testable against fakes, not just
/// [`attempt_verify_fallback`] in isolation (#3849 code-critic MEDIUM 2). Also
/// fixes #3849 code-critic MEDIUM 1: the pre-fix code re-probed exactly once,
/// instantly, after a successful fallback — racing a just-repaired but
/// slow-starting daemon (trusty-search's first-boot embedding-model download
/// notably) into a false `down`/`NOT VERIFIED`, the same race class #3833
/// already fixed for the kickstart path. `probe`/`wait`/`classify` are kept
/// generic (rather than calling `probe_member_health`/`std::thread::sleep`/
/// `classify_down_state` directly) so this composes hermetically in tests,
/// never sleeping or shelling out to `launchctl` in the test suite.
///
/// # Preconditions
/// Caller has already established the member is currently diagnosed
/// [`DownState::NotLoaded`] (`manage == ManageStrategy::Launchd`, health ==
/// `down`) — this function does not re-derive that starting condition.
/// # Postconditions
/// Returns `(health, down_state, verify_bootstrapped)`.
/// `verify_bootstrapped` is `true` iff [`attempt_verify_fallback`] found a
/// plist and attempted the fallback bootstrap, REGARDLESS of whether it
/// succeeded. When the fallback attempt did not run at all (no plist) or the
/// `bootstrap_fallback` call itself failed, `health`/`down_state` are
/// returned UNCHANGED (`health_str::DOWN` / `Some(DownState::NotLoaded)`) —
/// only a SUCCESSFUL fallback triggers the re-poll and re-classification.
/// When `remaining_budget` is already exhausted at the moment the fallback
/// succeeds, falls back to a single instant `probe()` (never an unbounded
/// wait) rather than skipping the re-probe entirely.
/// Test: `tests::apply_not_loaded_fallback_heals_after_poll_when_fallback_succeeds`,
/// `tests::apply_not_loaded_fallback_reports_still_not_loaded_when_fallback_fails`,
/// `tests::apply_not_loaded_fallback_noop_when_no_plist`,
/// `tests::apply_not_loaded_fallback_uses_instant_probe_when_budget_exhausted`.
///
/// `#[cfg(any(test, target_os = "macos"))]`: see [`attempt_verify_fallback`]'s
/// doc — same reasoning, same non-macOS-production dead-code hazard.
#[cfg(any(test, target_os = "macos"))]
fn apply_not_loaded_fallback<F, W, C>(
    env: &dyn super::service_bootstrap::ServiceEnv,
    binary: &str,
    manage: ManageStrategy,
    remaining_budget: Duration,
    mut probe: F,
    mut wait: W,
    classify: C,
) -> (String, Option<DownState>, bool)
where
    F: FnMut() -> String,
    W: FnMut(),
    C: Fn() -> DownState,
{
    let Some(succeeded) = attempt_verify_fallback(env, binary) else {
        return (
            health_str::DOWN.to_owned(),
            Some(DownState::NotLoaded),
            false,
        );
    };
    if !succeeded {
        return (
            health_str::DOWN.to_owned(),
            Some(DownState::NotLoaded),
            true,
        );
    }
    // #3849 MEDIUM 1: bounded re-poll, never a single instant re-probe — the
    // fallback just force-loaded the label, but the daemon behind it can
    // still take real wall-clock time to report healthy.
    let health = if remaining_budget.is_zero() {
        probe()
    } else {
        let (polled, _attempts) =
            poll_until_not_down(&mut probe, &mut wait, bounded_attempts(remaining_budget));
        polled
    };
    let down_state = if health == health_str::DOWN && manage == ManageStrategy::Launchd {
        Some(classify())
    } else {
        None
    };
    (health, down_state, true)
}

/// Real-wiring shell for [`apply_not_loaded_fallback`] — the only place that
/// names `RealServiceEnv`/`probe_member_health`/`classify_down_state`
/// (mirrors `service_bootstrap::bootstrap_member_service`'s split from
/// `bootstrap_one`).
///
/// Why: keeps [`verify_one`] itself free of platform `cfg` noise; on
/// non-macOS this is an unconditional no-op returning the SAME "untouched"
/// triple [`apply_not_loaded_fallback`] returns for its own no-plist case, so
/// callers never need to branch on platform.
/// What: on macOS, delegates to [`apply_not_loaded_fallback`] with
/// [`super::service_bootstrap::RealServiceEnv`] and the real probe/wait/
/// classify closures; on non-macOS, always `(down, Some(NotLoaded), false)`.
/// Test: side-effecting (real `launchctl` + sleep) on macOS; the decision
/// logic it wraps is `apply_not_loaded_fallback`'s own test suite.
#[cfg(target_os = "macos")]
fn apply_not_loaded_fallback_real(
    binary: &str,
    manage: ManageStrategy,
    remaining_budget: Duration,
) -> (String, Option<DownState>, bool) {
    apply_not_loaded_fallback(
        &super::service_bootstrap::RealServiceEnv,
        binary,
        manage,
        remaining_budget,
        || {
            probe_member_health(binary, manage)
                .health_string()
                .to_owned()
        },
        || std::thread::sleep(POLL_INTERVAL),
        || classify_down_state(binary),
    )
}

#[cfg(not(target_os = "macos"))]
fn apply_not_loaded_fallback_real(
    _binary: &str,
    _manage: ManageStrategy,
    _remaining_budget: Duration,
) -> (String, Option<DownState>, bool) {
    (
        health_str::DOWN.to_owned(),
        Some(DownState::NotLoaded),
        false,
    )
}

/// Verify one daemon member, applying the #2498 kickstart retry + #3833 poll
/// wait when needed (bounded by the #3836 aggregate poll budget), and the
/// #3841 second-layer bootstrap-fallback attempt for a `NotLoaded` diagnosis.
///
/// Why: isolates the per-member side effect (probe, maybe kickstart, poll,
/// classify, maybe fallback-bootstrap) so [`run_verify_tail`] stays a plain
/// fold over `selected`.
/// What: probes health; if [`needs_kickstart`]:
/// - and `remaining_budget` is already exhausted (#3836), skips the poll
///   entirely (only the instant probe already taken) and flags
///   `budget_exhausted: true` — no kickstart, no wait, no `launchctl` calls
///   for this member;
/// - otherwise, attempts one kickstart, prints a one-line "waiting for
///   services to start..." indication, then polls via [`poll_until_not_down`]
///   for [`bounded_attempts`]`(remaining_budget)` attempts (never more than
///   [`POLL_MAX_ATTEMPTS`], and fewer when the aggregate budget is running
///   low) instead of a single instant re-probe.
///
/// If the member is STILL `down` after all that, classifies WHY via
/// [`classify_down_state`] regardless of whether the budget was exhausted —
/// that check is a single cheap `launchctl list`, not a poll, so it's never
/// budget-gated. When the classification is [`DownState::NotLoaded`], calls
/// [`apply_not_loaded_fallback_real`] (#3841); on a successful fallback,
/// re-probes (via the SAME bounded poll machinery, #3849 MEDIUM 1) and
/// re-classifies so the returned row reflects the POST-repair state, not the
/// stale diagnosis. `remaining_budget` for that second poll is recomputed
/// from `start.elapsed()` rather than reusing the raw parameter, so it
/// correctly reflects whatever the kickstart poll immediately above already
/// spent within this SAME member's turn.
/// #4246: takes `kickstarter: &dyn Kickstarter` rather than calling
/// [`kickstart`] directly, so the probe→gate→repair decision is testable against
/// a fake — see [`Kickstarter`] for why that is the only test shape that could
/// have caught this bug. [`verify_one`] is the real-wiring shell; this mirrors
/// the `apply_not_loaded_fallback` / `apply_not_loaded_fallback_real` split
/// immediately above.
/// #12875: `launchd` says whether this host runs launchd. Before any of the
/// above, a member whose probe would start it is skipped while a member it needs
/// to start is down, and off macOS a refused member started only by launchd is
/// returned at once with no kickstart or poll, its health `skipped` (#14016);
/// both rows carry `not_applicable`, see `super::not_applicable`.
/// Test: `tests::verify_one_does_not_kickstart_a_healthy_launchd_daemon`,
/// `tests::verify_one_kickstarts_a_genuinely_down_launchd_daemon`,
/// `tests::verify_one_off_macos_excuses_a_refused_launchd_daemon_12875`,
/// `tests::verify_one_off_macos_still_fails_a_daemon_that_answers_badly_12875`;
/// the remaining decision halves are `needs_kickstart`, `poll_until_not_down`,
/// `bounded_attempts`, `classify_down_state_from_entry`,
/// `apply_not_loaded_fallback`.
fn verify_one_with(
    m: &StableMember,
    remaining_budget: Duration,
    kickstarter: &dyn Kickstarter,
    launchd: bool,
) -> VerifyRow {
    use super::not_applicable::{dependency_down, launchd_only, probe_dependency};
    let start = Instant::now();
    let row = |health: &str, why: String| VerifyRow {
        member: m.crate_name.clone(),
        health: health.to_owned(),
        kickstarted: false,
        required: m.required,
        soft: m.soft,
        budget_exhausted: false,
        down_state: None,
        verify_bootstrapped: false,
        not_applicable: Some(why),
    };
    // #12875: probing trusty-analyze starts it; with trusty-search down it fails.
    if let Some(why) = dependency_down(&m.binary, &probe_dependency) {
        return row(health_str::UNKNOWN, why);
    }
    // #4246: keep the TYPED outcome — `health` is for display, `outcome` is what
    // may authorise a restart. Collapsing them is the bug.
    let outcome = probe_member_health(&m.binary, m.manage);
    // #12875: off macOS nothing started this member, so its refusal is expected.
    if let Some(why) = launchd_only(m.manage, &outcome, launchd) {
        // #14016: a check that cannot run here is skipped, never `down`.
        return row(health_str::SKIPPED, why.to_owned());
    }
    let mut health = outcome.health_string().to_owned();
    let mut kickstarted = false;
    let mut budget_exhausted = false;
    if needs_kickstart(&outcome, m.manage) {
        if remaining_budget.is_zero() {
            budget_exhausted = true;
        } else {
            kickstarted = true;
            let _ = kickstarter.kickstart(&m.binary);
            eprintln!("  waiting for {} to start...", m.binary);
            let (polled_health, _attempts) = poll_until_not_down(
                || {
                    probe_member_health(&m.binary, m.manage)
                        .health_string()
                        .to_owned()
                },
                || std::thread::sleep(POLL_INTERVAL),
                bounded_attempts(remaining_budget),
            );
            health = polled_health;
        }
    }
    let mut down_state = if health == health_str::DOWN && m.manage == ManageStrategy::Launchd {
        Some(classify_down_state(&m.binary))
    } else {
        None
    };

    // #3841 belt-and-braces (layer 2): a `NotLoaded` diagnosis here means the
    // label was never bootstrapped by ANY earlier step this run took. Try
    // the installer's own fallback bootstrap one more time; on success,
    // `apply_not_loaded_fallback_real` re-polls (bounded by whatever of
    // `remaining_budget` is left after the kickstart phase above) rather than
    // a single racy instant probe (#3849 MEDIUM 1).
    let mut verify_bootstrapped = false;
    if matches!(down_state, Some(DownState::NotLoaded)) {
        let remaining_now = remaining_budget.saturating_sub(start.elapsed());
        let (new_health, new_down_state, attempted) =
            apply_not_loaded_fallback_real(&m.binary, m.manage, remaining_now);
        verify_bootstrapped = attempted;
        health = new_health;
        down_state = new_down_state;
    }

    VerifyRow {
        member: m.crate_name.clone(),
        health,
        kickstarted,
        required: m.required,
        soft: m.soft,
        budget_exhausted,
        down_state,
        verify_bootstrapped,
        not_applicable: None,
    }
}

/// Real-wiring shell for [`verify_one_with`] — the only place that names
/// [`RealKickstarter`].
///
/// Why: keeps [`run_verify_tail`]'s fold free of the seam, and keeps
/// `launchctl kickstart -k` reachable from exactly one call site (mirrors
/// `apply_not_loaded_fallback_real`'s split from `apply_not_loaded_fallback`).
/// What: delegates to [`verify_one_with`] with the production kickstarter.
/// Test: side-effecting (real `launchctl` + sleep); the decision it wraps is
/// `verify_one_with`'s own test suite.
fn verify_one(m: &StableMember, remaining_budget: Duration) -> VerifyRow {
    // #12875: the host's own launchd answer, never a guess.
    let launchd = super::not_applicable::host_has_launchd();
    verify_one_with(m, remaining_budget, &RealKickstarter, launchd)
}

/// Run the install tail's project stages unless `euid` is root (#10320).
///
/// Why: under `sudo tctl install`, the `.mcp.json` patch and project setup
/// wrote root-owned files into the user's project and dialled root's sockets.
/// Install must still work as root, so the stages are skipped, not refused.
/// What: when [`super::ensure::root_guard::check`] refuses `euid`, prints
/// [`super::ensure::root_guard::INSTALL_ROOT_SKIP`] to stderr and returns
/// a pass, so the skip leaves the install exit code unchanged. Otherwise
/// patches `<root>/.mcp.json`, runs the index/palace stages, and returns the
/// ensure report's `all_ok` with the stages that were skipped (#13727); `home`
/// is never a project folder for them. Outside a project folder the
/// `.mcp.json` patch is skipped too, and in a folder that cannot be examined it
/// is refused with a reason and the pass fails (#13454).
/// Test: `root_install_tail_writes_no_mcp_json`,
/// `no_project_folder_installs_with_exit_0_and_names_the_skip_13727`,
/// `a_read_only_non_project_cwd_installs_with_exit_0_13454`,
/// `an_unexaminable_folder_installs_with_exit_2_and_no_mcp_json_13454`,
/// `a_failed_mcp_patch_inside_a_project_still_exits_2_13454`.
pub(super) fn project_stages(
    euid: Option<u32>,
    root: &std::path::Path,
    home: Option<&std::path::Path>,
) -> EnsureTail {
    use super::ensure::{project_setup, report::EnsureReport, root_guard};
    use super::runtime::block_on;

    if root_guard::check(euid).is_err() {
        eprintln!("{}", root_guard::INSTALL_ROOT_SKIP);
        return true.into();
    }
    let (mcp_members, stages) = block_on(project_setup::run_stages(root, home));
    // `wait`/`ready` are not evaluated here — `install`'s verify tail uses its
    // own targeted daemon health + kickstart retry instead of `ensure --wait`'s
    // generic readiness poll.
    let mut report = EnsureReport::build(mcp_members, stages, false, false);
    // #13454: this row exists only when the patch did not run.
    let refused = report
        .stages
        .iter()
        .find(|s| !s.ok && s.stage == project_setup::STAGE_MCP)
        .cloned();
    report.stages.retain(|s| s.skipped.is_some());
    EnsureTail {
        ok: report.all_ok,
        skipped: report.stages,
        refused,
    }
}

/// Run the post-install verify tail over the selected members (#2560).
///
/// Why: THE entry point `install::run` calls (unless `--no-verify`) right
/// after `install_all` — the final "did this actually work" pass.
/// What: runs the `.mcp.json` patch + project-setup stages (reusing
/// `ensure`'s own logic, not its CLI render, so no duplicate JSON/stdout is
/// emitted), then verifies every DAEMON member in `selected` (with the #2498
/// kickstart retry), and builds the report.
/// #12485: `service_enabled == false` (`--no-service`) runs neither the
/// project stages nor any daemon probe; see [`run_verify_tail_with`].
/// Test: side-effecting (filesystem + network + subprocess); the pure pieces
/// it composes (`needs_kickstart`, `VerifyTailReport::build`) are unit tested,
/// and the opt-out branch by `tests::no_service_verify_probes_no_daemon_12485`.
pub fn run_verify_tail(selected: &[StableMember], service_enabled: bool) -> VerifyTailReport {
    run_verify_tail_with(
        selected,
        service_enabled,
        || {
            let root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            // #10320: as root, skip the project stages; install itself still runs.
            let home = dirs::home_dir();
            project_stages(
                super::ensure::root_guard::effective_uid(),
                &root,
                home.as_deref(),
            )
        },
        verify_one,
    )
}

/// [`run_verify_tail`] with its daemon-touching steps behind closures (#12485).
///
/// Why: `--no-service` must not dial, wait on, or start a daemon. A probe of
/// trusty-analyze starts it (#6350) and a down launchd member costs a ~60s
/// poll, so the opt-out has to stop before either runs; the closures let a
/// test count that nothing ran.
/// What: when `!service_enabled`, returns [`VerifyTailReport::services_skipped`]
/// without calling `stages` or `verify`. Otherwise runs `stages` (the ensure
/// verdict), then `verify` per daemon member under the aggregate budget.
/// Test: `tests::no_service_verify_probes_no_daemon_12485`,
/// `tests::service_verify_still_probes_every_daemon_12485`.
pub(super) fn run_verify_tail_with<S, E, V>(
    selected: &[StableMember],
    service_enabled: bool,
    stages: S,
    mut verify: V,
) -> VerifyTailReport
where
    S: FnOnce() -> E,
    E: Into<EnsureTail>,
    V: FnMut(&StableMember, Duration) -> VerifyRow,
{
    // #12485: the opt-out skips every step that can reach a daemon.
    if !service_enabled {
        return VerifyTailReport::services_skipped(selected);
    }
    let ensure = stages();

    // #3836 MEDIUM fix: `verify_one` folds sequentially over every daemon
    // member, and each one's poll wait can run up to ~55s — an AGGREGATE
    // budget (recomputed fresh from `budget_clock` before every member, so it
    // shrinks in real time as earlier members consume it) caps the total
    // time this loop can spend polling, so several simultaneously-stuck
    // daemons stall the installer by ~2 minutes at worst, not ~4-5.
    let budget_clock = Instant::now();
    let members: Vec<VerifyRow> = selected
        .iter()
        .filter(|m| m.daemon)
        .map(|m| {
            let remaining = AGGREGATE_POLL_BUDGET.saturating_sub(budget_clock.elapsed());
            verify(m, remaining)
        })
        .collect();

    VerifyTailReport::build(ensure, members)
}

/// Whether stdout is a terminal (controls ANSI colour in [`print_human`]).
///
/// Why: a piped/CI invocation (e.g. inside `curl | sh`) must not emit raw
/// escape codes into a log file.
/// What: `true` iff stdout is a TTY.
/// Test: none; a one-line `IsTerminal` read whose value depends on the
/// harness's fds.
fn use_color() -> bool {
    std::io::IsTerminal::is_terminal(&std::io::stdout())
}

/// Render `label` in green (colour) or plain text.
fn colour(label: &str, ansi: &str) -> String {
    if use_color() {
        format!("\x1b[{ansi}m{label}\x1b[0m")
    } else {
        label.to_owned()
    }
}

/// The per-row annotation `print_human` appends after the health string.
///
/// Why: Extracted as a pure function (rather than inline in `print_human`) so
/// the demo-relevant wording can be unit-tested without capturing stdout —
/// mirrors the pattern used throughout this crate (e.g. `install.rs`'s
/// `select_prebuilt_bin_path`) for exactly this reason. #3797 critic finding
/// (MEDIUM, demo-relevant): an OPTIONAL daemon that installed but whose
/// launchd bootstrap failed reports health `down`, which previously got NO
/// qualifier here — a bare `trusty-console  down` printed immediately above
/// the green `VERIFIED` line reads as alarming to a demo viewer even though
/// [`VerifyTailReport::build`] already correctly excludes it from the
/// verdict/exit code. Widening the condition to cover `down` (not just
/// `not_installed`) makes the annotation match the verdict's own tolerance.
/// #3833: a member still `down` after the poll wait now carries a
/// [`DownState`] diagnosis — that always wins (it is a DIAGNOSIS, not a
/// reassurance, so it is shown for REQUIRED members too, just without the
/// "optional" framing). #3841: `verify_bootstrapped` adds its own note —
/// `", fallback attempted"` appended to a diagnosis that is STILL present
/// (the second-layer repair also failed or the label remained unloaded), or
/// `" (bootstrapped by installer)"` on its own when the fallback resolved the
/// problem (`down_state` is `None` again).
/// What: `" (<down-state phrase>[, fallback attempted])"` (optionally
/// `"optional, "`-prefixed) when `down_state` is `Some`;
/// `" (bootstrapped by installer)"` when `verify_bootstrapped` resolved the
/// member; `" (kickstarted)"` when a retry fired and the member came back
/// healthy; `" (optional, skipped)"` when the member is OPTIONAL and
/// `not_installed`; otherwise empty.
/// Test: `tests::optional_annotation_covers_not_installed_and_down`,
/// `tests::optional_annotation_reports_down_state`,
/// `tests::optional_annotation_reports_verify_bootstrapped`.
fn optional_annotation(m: &VerifyRow) -> String {
    // #12875: the reason a row does not count is the whole annotation.
    if let Some(why) = &m.not_applicable {
        return format!(" ({why})");
    }
    if let Some(reason) = &m.down_state {
        let phrase = reason.phrase();
        let phrase = if m.verify_bootstrapped {
            format!("{phrase}, fallback attempted")
        } else {
            phrase
        };
        return if m.required {
            format!(" ({phrase})")
        } else {
            format!(" (optional, {phrase})")
        };
    }
    if m.verify_bootstrapped {
        return " (bootstrapped by installer)".to_owned();
    }
    if m.kickstarted {
        " (kickstarted)".to_owned()
    } else if !m.required && m.health == health_str::NOT_INSTALLED {
        " (optional, skipped)".to_owned()
    } else {
        String::new()
    }
}

/// Whether any member in `members` had its poll wait skipped because the
/// #3836 aggregate poll budget was already exhausted.
///
/// Why: extracted as a pure, unit-testable predicate so [`print_human`]'s
/// "budget exhausted" summary note is driven by a tested decision, not
/// inline logic only exercisable via stdout capture.
/// What: `true` iff any row has `budget_exhausted: true`.
/// Test: `tests::any_budget_exhausted_*`.
fn any_budget_exhausted(members: &[VerifyRow]) -> bool {
    members.iter().any(|m| m.budget_exhausted)
}

/// The ensure part of the summary: one verdict row, one row per skipped stage,
/// and the refused `.mcp.json` patch (#13454).
///
/// Test: `install::no_project_tests::no_project_folder_installs_with_exit_0_and_names_the_skip_13727`.
pub(super) fn ensure_lines(report: &VerifyTailReport) -> Vec<String> {
    let mark = if report.ensure_ok { "ok" } else { "FAILED" };
    let mut lines = vec![format!("{:<20} {mark}", "ensure")];
    let rows = report.ensure_skipped.iter().chain(&report.ensure_refused);
    lines.extend(rows.map(|s| s.human_line(20)));
    lines
}

/// The final verdict text and its ANSI colour.
///
/// Why (#13727): a run that skipped a stage passed, but did not verify that
/// stage, so its last line must not read VERIFIED.
/// What: NOT VERIFIED for any failure, then the names of the skipped stages,
/// then VERIFIED.
/// Test: `install::no_project_tests::no_project_folder_installs_with_exit_0_and_names_the_skip_13727`,
/// `install::no_project_tests::a_health_failure_outside_a_project_still_exits_2_13727`.
pub(super) fn verdict(report: &VerifyTailReport) -> (String, &'static str) {
    if !report.verified {
        return ("NOT VERIFIED".to_owned(), "31");
    }
    let Some(first) = report.ensure_skipped.first() else {
        return ("VERIFIED".to_owned(), "32");
    };
    let stages: Vec<&str> = report
        .ensure_skipped
        .iter()
        .map(|s| s.stage.as_str())
        .collect();
    let why = first.skipped.unwrap_or_default();
    (
        format!("PASSED, except skipped ({why}): {}", stages.join(", ")),
        "33",
    )
}

/// Print the final human-readable verify-tail summary — green/red pass/fail.
///
/// Why: the last thing the `curl | sh` one-liner (via `install.sh` ->
/// `tctl install`) prints must be an unambiguous verified/not-verified signal.
/// What: prints the ensure verdict, one line per daemon member (noting a
/// kickstart retry, a #3833 `down_state` diagnosis, or an optional-and-
/// tolerated bad health via [`optional_annotation`]); when
/// [`any_budget_exhausted`] (#3836), one summary note (not repeated per row)
/// pointing the operator at re-running `tctl install`; and a final
/// colour-coded [`verdict`] line.
/// Test: side-effect-only (stdout); the annotation text is unit-tested via
/// `optional_annotation`/`any_budget_exhausted` and the data they read via
/// `VerifyTailReport::build`.
pub fn print_human(report: &VerifyTailReport) {
    println!("tctl install — verify");
    // #12485: state the skipped checks and the command, not a down verdict.
    if let Some(skipped) = &report.services_skipped {
        println!("  daemons not started or checked ({})", skipped.reason);
        if !skipped.daemons.is_empty() {
            println!("  skipped: {}", skipped.daemons.join(", "));
        }
        println!("  to start and check them: {}", skipped.run);
        println!("  {}", skipped.then);
        println!(
            "verify: {} (binaries and versions)",
            colour("VERIFIED", "32")
        );
        return;
    }
    for line in ensure_lines(report) {
        println!("  {line}");
    }
    for m in &report.members {
        println!("  {:<20} {}{}", m.member, m.health, optional_annotation(m));
    }
    if any_budget_exhausted(&report.members) {
        println!(
            "  note: poll budget exhausted — giving up on remaining members; \
             re-run `tctl install` to check them again"
        );
    }
    let (text, ansi) = verdict(report);
    println!("verify: {}", colour(&text, ansi));
}

#[cfg(test)]
#[path = "verify_tail_tests.rs"]
mod tests;
