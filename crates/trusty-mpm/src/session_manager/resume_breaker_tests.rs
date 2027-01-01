//! Tests for the #6568 auto-resume circuit breaker.
//!
//! Why: the live defect is a two-process, 60-second cycle that ran 2,128 times
//! in 48 hours. Reproducing it means driving the SAME two calls the daemon and
//! the supervisor make — `mark_runtime_exited_stopped` and `resume_auto` — with
//! a compressed window, and asserting the streak eventually parks the session.
//! What: the pure-policy cases against [`super::resume_breaker::evaluate`], the
//! sidecar's failure paths, and the end-to-end park/unpark cycle against a real
//! [`SessionManager`] on a [`FakeNoopTmuxDriver`].
//! Test: this is the test module.

use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeDelta, Utc};

use super::record::{ManagedSessionId, ManagedSessionState, StopCause};
use super::resume_breaker::{
    AUTO_RESUME_TOTAL_WINDOW_SECS, AutoResumeRefusal, BreakerVerdict, DEFAULT_MAX_CONSECUTIVE,
    ENV_BOOT_GRACE_SECS, ENV_FLAP_WINDOW_SECS, ENV_MAX_CONSECUTIVE, FlapState, ResumeBreakerConfig,
    ResumeBreakerStore, counted_resumes, evaluate,
};
use super::{FakeNoopTmuxDriver, SessionManager};

// -------------------------------------------------------------------------
// Config
// -------------------------------------------------------------------------

#[test]
fn config_defaults() {
    let cfg = ResumeBreakerConfig::default();
    assert_eq!(cfg.flap_window, Duration::from_secs(120));
    assert_eq!(cfg.max_consecutive, DEFAULT_MAX_CONSECUTIVE);
    assert_eq!(cfg.boot_grace, Duration::from_secs(600));
}

#[test]
fn config_env_parsing() {
    let cfg = ResumeBreakerConfig::from_env_with(|k| match k {
        ENV_FLAP_WINDOW_SECS => Some(" 45 ".to_string()),
        ENV_MAX_CONSECUTIVE => Some("3".to_string()),
        ENV_BOOT_GRACE_SECS => Some("0".to_string()),
        _ => None,
    });
    assert_eq!(cfg.flap_window, Duration::from_secs(45));
    assert_eq!(cfg.max_consecutive, 3);
    assert_eq!(cfg.boot_grace, Duration::ZERO, "zero disables the grace");

    // Garbage falls back rather than silently disabling the breaker.
    let cfg = ResumeBreakerConfig::from_env_with(|_| Some("nope".to_string()));
    assert_eq!(cfg, ResumeBreakerConfig::default());

    // A zero threshold would park a session on its zeroth flap — normalised.
    let cfg =
        ResumeBreakerConfig::from_env_with(|k| (k == ENV_MAX_CONSECUTIVE).then(|| "0".to_string()));
    assert_eq!(cfg.max_consecutive, 1);
}

// -------------------------------------------------------------------------
// Pure policy
// -------------------------------------------------------------------------

fn cfg(window_secs: u64, k: u32) -> ResumeBreakerConfig {
    ResumeBreakerConfig {
        flap_window: Duration::from_secs(window_secs),
        max_consecutive: k,
        boot_grace: Duration::ZERO,
    }
}

#[test]
fn evaluate_resets_without_a_prior_auto_resume() {
    // A session nobody auto-resumed cannot be evidence that auto-resume is
    // failing to fix anything — the very first crash must stay resumable.
    let v = evaluate(&cfg(120, 3), &FlapState::default(), Utc::now());
    assert_eq!(v, BreakerVerdict::Reset);
}

#[test]
fn evaluate_resets_for_a_slow_death() {
    let now = Utc::now();
    let state = FlapState {
        last_auto_resume_at: Some(now - TimeDelta::seconds(500)),
        consecutive: 2,
        ..FlapState::default()
    };
    assert_eq!(evaluate(&cfg(120, 3), &state, now), BreakerVerdict::Reset);
}

#[test]
fn evaluate_counts_a_fast_death() {
    let now = Utc::now();
    let state = FlapState {
        last_auto_resume_at: Some(now - TimeDelta::seconds(60)),
        consecutive: 1,
        ..FlapState::default()
    };
    assert_eq!(
        evaluate(&cfg(120, 5), &state, now),
        BreakerVerdict::Counting { consecutive: 2 }
    );
}

#[test]
fn evaluate_parks_at_the_threshold() {
    let now = Utc::now();
    let state = FlapState {
        last_auto_resume_at: Some(now - TimeDelta::seconds(60)),
        consecutive: 2,
        ..FlapState::default()
    };
    assert_eq!(
        evaluate(&cfg(120, 3), &state, now),
        BreakerVerdict::Park { consecutive: 3 }
    );
}

#[test]
fn evaluate_resets_on_a_backwards_clock() {
    // A death "before" the resume that preceded it is a clock step, not the
    // fastest possible death. Reading it as age zero would park a healthy
    // session the moment NTP corrected the host.
    let now = Utc::now();
    let state = FlapState {
        last_auto_resume_at: Some(now + TimeDelta::seconds(600)),
        consecutive: 4,
        ..FlapState::default()
    };
    assert_eq!(evaluate(&cfg(120, 5), &state, now), BreakerVerdict::Reset);
}

#[test]
fn a_zero_window_disables_the_breaker() {
    // The documented escape hatch: no death is ever inside a zero-length
    // window, so an operator can restore the pre-#6568 behavior exactly.
    let now = Utc::now();
    let state = FlapState {
        last_auto_resume_at: Some(now),
        consecutive: 99,
        ..FlapState::default()
    };
    assert_eq!(evaluate(&cfg(0, 1), &state, now), BreakerVerdict::Reset);
}

#[test]
fn verdict_reports_its_streak_length() {
    assert_eq!(BreakerVerdict::Reset.consecutive(), 0);
    assert_eq!(BreakerVerdict::Counting { consecutive: 2 }.consecutive(), 2);
    assert_eq!(BreakerVerdict::Park { consecutive: 7 }.consecutive(), 7);
}

// -------------------------------------------------------------------------
// Sidecar store — including the failure paths (Fail-Open Check)
// -------------------------------------------------------------------------

#[tokio::test]
async fn store_round_trips_state() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let id = ManagedSessionId::new();
    let now = Utc::now();
    {
        let mut store = ResumeBreakerStore::load(tmp.path()).await;
        store.note_auto_resume(&id, now).await.expect("stamp");
        assert_eq!(
            store.record_death(&id, &cfg(120, 3), now).await,
            BreakerVerdict::Counting { consecutive: 1 }
        );
    }
    // A fresh load in a DIFFERENT process sees the same counter — this is why
    // the sidecar exists at all (the reaper and the poller are separate
    // processes).
    let mut reloaded = ResumeBreakerStore::load(tmp.path()).await;
    assert_eq!(reloaded.state_of(&id).await.consecutive, 1);
}

/// The cross-process contract at the store level: a write by ANOTHER instance
/// over the same file is visible to the next read, without reconstruction.
///
/// Why: a store that loaded once and never re-read is exactly the defect the
/// critic round found — the daemon's copy would never see the supervisor's
/// stamp, so every death evaluated as `Reset` and the breaker could not trip.
/// Test: this is the test. RED before the fix: `store_b` kept its load-time map.
#[tokio::test]
async fn an_external_write_is_picked_up_by_the_next_read() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let id = ManagedSessionId::new();
    let now = Utc::now();

    let mut store_a = ResumeBreakerStore::load(tmp.path()).await;
    let mut store_b = ResumeBreakerStore::load(tmp.path()).await;
    assert_eq!(store_b.state_of(&id).await, FlapState::default());

    store_a.note_auto_resume(&id, now).await.expect("stamp");

    assert_eq!(
        store_b.state_of(&id).await.last_auto_resume_at,
        Some(now),
        "a read must reconcile with disk before answering (#6568)"
    );
}

/// A same-length rewrite is still picked up — the class an (mtime, len)
/// fingerprint short-circuit would have missed.
///
/// Why: this payload keeps a constant serialized length across a cycle (a
/// fixed-width timestamp restamped, a counter stepping 1 -> 2 -> 3), so `len`
/// contributes nothing and freshness would rest on mtime alone. On a
/// filesystem with 1-second mtime resolution the two writes land in one tick,
/// compare equal, and the reload that this whole file exists for is skipped.
/// `ResumeBreakerStore` therefore reloads unconditionally; this asserts the
/// resulting behavior rather than the absence of the optimisation.
/// What: writes the sidecar twice with byte-identical LENGTHS and different
/// counter values, and requires the second to be visible.
/// Test: this is the test.
#[tokio::test]
async fn a_same_length_external_rewrite_is_still_picked_up() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let id = ManagedSessionId::new();
    let now = Utc::now();

    let mut writer = ResumeBreakerStore::load(tmp.path()).await;
    let mut reader = ResumeBreakerStore::load(tmp.path()).await;

    writer.note_auto_resume(&id, now).await.expect("stamp");
    let first = writer.record_death(&id, &cfg(3600, 9), now).await;
    assert_eq!(first, BreakerVerdict::Counting { consecutive: 1 });
    let len_after_first = std::fs::metadata(tmp.path().join(ResumeBreakerStore::FILE_NAME))
        .expect("sidecar exists")
        .len();
    assert_eq!(reader.state_of(&id).await.consecutive, 1);

    // 1 -> 2 is a single-digit step, so the file is the same size as before.
    let second = writer.record_death(&id, &cfg(3600, 9), now).await;
    assert_eq!(second, BreakerVerdict::Counting { consecutive: 2 });
    let len_after_second = std::fs::metadata(tmp.path().join(ResumeBreakerStore::FILE_NAME))
        .expect("sidecar exists")
        .len();
    assert_eq!(
        len_after_first, len_after_second,
        "the premise of this test is that the length does not move"
    );

    assert_eq!(
        reader.state_of(&id).await.consecutive,
        2,
        "a same-length rewrite must still reach the other instance (#6568)"
    );
}

/// The other half: one instance's write must not erase rows another added.
#[tokio::test]
async fn a_write_does_not_erase_another_instances_rows() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (a, b) = (ManagedSessionId::new(), ManagedSessionId::new());
    let now = Utc::now();

    let mut store_a = ResumeBreakerStore::load(tmp.path()).await;
    let mut store_b = ResumeBreakerStore::load(tmp.path()).await;

    store_a.note_auto_resume(&a, now).await.expect("stamp");
    store_b.note_auto_resume(&b, now).await.expect("stamp");

    let mut reader = ResumeBreakerStore::load(tmp.path()).await;
    assert_eq!(reader.state_of(&a).await.last_auto_resume_at, Some(now));
    assert_eq!(reader.state_of(&b).await.last_auto_resume_at, Some(now));
}

#[tokio::test]
async fn store_survives_a_missing_file() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut store = ResumeBreakerStore::load(tmp.path()).await;
    assert_eq!(
        store.state_of(&ManagedSessionId::new()).await,
        FlapState::default()
    );
}

/// #14317: a corrupt sidecar opens without an error, but FAILS CLOSED.
///
/// What: the store loads and a death still gets a verdict, but no automatic
/// resume may be stamped and no write replaces the corrupt bytes.
/// Test: this is the test.
#[tokio::test]
async fn store_survives_a_corrupt_file() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join(ResumeBreakerStore::FILE_NAME);
    std::fs::write(&path, "{ not json").expect("write corrupt sidecar");
    let id = ManagedSessionId::new();
    let now = Utc::now();
    let mut store = ResumeBreakerStore::load(tmp.path()).await;
    assert_eq!(store.state_of(&id).await, FlapState::default());
    assert_eq!(
        store.record_death(&id, &cfg(120, 1), now).await,
        BreakerVerdict::Reset,
        "an uncountable death is not counted"
    );
    let refused = store
        .note_auto_resume(&id, now)
        .await
        .expect_err("no stamp over a corrupt file");
    assert!(refused.contains("tm session resume"), "{refused}");
    assert!(matches!(
        store.auto_resume_check(&id, now).await,
        Err(AutoResumeRefusal::Unreadable(_))
    ));
    store.note_operator_resume(&id).await;
    assert_eq!(
        std::fs::read_to_string(&path).expect("read sidecar"),
        "{ not json",
        "no write may replace a corrupt counter file"
    );
}

/// #14317: the 24 h boundary of the total, with the clock passed in.
///
/// Test: this is the test.
#[test]
fn the_total_window_is_24_hours() {
    let now = Utc::now();
    let day = TimeDelta::seconds(AUTO_RESUME_TOTAL_WINDOW_SECS);
    let state = FlapState {
        auto_resumes: vec![
            now - day,
            now - day + TimeDelta::seconds(1),
            now,
            now + TimeDelta::seconds(5),
        ],
        ..FlapState::default()
    };
    assert_eq!(
        counted_resumes(&state, now),
        3,
        "exactly 24 h old no longer counts; a future stamp still does"
    );
}

#[tokio::test]
async fn a_reset_forgets_the_stamp_as_well_as_the_count() {
    // After a slow death the previous auto-resume is no longer the thing this
    // session died after, so the NEXT death must not be attributed to it.
    // #14317: the reset keeps the 24 h total of automatic resumes.
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let id = ManagedSessionId::new();
    let now = Utc::now();
    let resumed_at = now - TimeDelta::seconds(500);
    let mut store = ResumeBreakerStore::load(tmp.path()).await;
    store
        .note_auto_resume(&id, resumed_at)
        .await
        .expect("stamp");
    assert_eq!(
        store.record_death(&id, &cfg(120, 2), now).await,
        BreakerVerdict::Reset
    );
    assert_eq!(
        store.state_of(&id).await,
        FlapState {
            auto_resumes: vec![resumed_at],
            ..FlapState::default()
        }
    );
    // A second death immediately afterwards is still not a flap.
    assert_eq!(
        store.record_death(&id, &cfg(120, 2), now).await,
        BreakerVerdict::Reset
    );
}

#[tokio::test]
async fn a_fast_death_after_an_auto_resume_counts() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let id = ManagedSessionId::new();
    let now = Utc::now();
    let mut store = ResumeBreakerStore::load(tmp.path()).await;
    store.note_auto_resume(&id, now).await.expect("stamp");
    assert_eq!(
        store
            .record_death(&id, &cfg(120, 9), now + TimeDelta::seconds(30))
            .await,
        BreakerVerdict::Counting { consecutive: 1 }
    );
}

// -------------------------------------------------------------------------
// End to end, through the real SessionManager
// -------------------------------------------------------------------------

/// A relauncher that always reports a verified runtime.
///
/// #10356: `resume_auto` fails closed with no relauncher installed, so the
/// breaker cycle needs one that succeeds. The pane is unchanged, so the
/// session still dies again on the next reap.
struct AlwaysRuns;

#[async_trait::async_trait]
impl super::relaunch::RuntimeRelauncher for AlwaysRuns {
    async fn relaunch(&self, _record: &super::SessionRecord) -> Result<(), String> {
        Ok(())
    }
}

/// A session workspace inside the test's own temp dir.
///
/// #8838: every stop writes `<workspace>/.trusty-mpm/scrollback.txt`, so a
/// shared workspace such as `/tmp` leaks a project marker into the temp root.
fn fixture_workspace(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("create fixture workspace");
    ws
}

/// Build an isolated manager whose breaker parks after `k` fast deaths, and
/// seed one `Active` session on a fake tmux driver.
async fn seeded(dir: &tempfile::TempDir, k: u32) -> (Arc<SessionManager>, ManagedSessionId) {
    seeded_with_grace(dir, k, Duration::ZERO).await
}

/// [`seeded`] with a boot grace window (#10356).
async fn seeded_with_grace(
    dir: &tempfile::TempDir,
    k: u32,
    boot_grace: Duration,
) -> (Arc<SessionManager>, ManagedSessionId) {
    let mut mgr = SessionManager::new(dir.path(), Arc::new(FakeNoopTmuxDriver))
        .await
        .expect("session manager");
    // A one-hour window makes every death in this test a "fast" one without
    // any sleeping; `k` is the only knob under test.
    mgr.set_resume_breaker_config(ResumeBreakerConfig {
        flap_window: Duration::from_secs(3600),
        max_consecutive: k,
        boot_grace,
    });
    let mgr = Arc::new(mgr);
    assert!(mgr.install_relauncher(Arc::new(AlwaysRuns)));
    let ws = fixture_workspace(dir);
    let record = mgr
        .create("flap-test".into(), Some(ws.clone()), None, None, None, None)
        .await
        .expect("create");
    let id = record.id;
    mgr.set_workspace(&id, ws, ManagedSessionState::Active)
        .await
        .expect("set Active");
    (mgr, id)
}

/// Drive one full cycle of the live defect: the reaper marks the session
/// `Stopped`, the supervisor auto-resumes it, and the pane is unchanged so it
/// dies again. Returns the record as the reaper left it.
async fn one_cycle(mgr: &Arc<SessionManager>, id: &ManagedSessionId) -> super::SessionRecord {
    let stopped = mgr
        .mark_runtime_exited_stopped(id)
        .await
        .expect("mark stopped");
    if stopped.is_auto_resumable() {
        mgr.resume_auto(id).await.expect("auto-resume");
    }
    stopped
}

/// Build a manager over an EXISTING data dir, without re-seeding a record.
///
/// Why: the production topology has two `SessionManager`s over one directory —
/// the daemon's and `tm supervisor`'s. Reproducing it needs a second manager
/// that adopts the first's store rather than creating its own session.
async fn attach(dir: &tempfile::TempDir, k: u32) -> Arc<SessionManager> {
    let mut mgr = SessionManager::new(dir.path(), Arc::new(FakeNoopTmuxDriver))
        .await
        .expect("session manager");
    mgr.set_resume_breaker_config(ResumeBreakerConfig {
        flap_window: Duration::from_secs(3600),
        max_consecutive: k,
        boot_grace: Duration::ZERO,
    });
    let mgr = Arc::new(mgr);
    assert!(mgr.install_relauncher(Arc::new(AlwaysRuns)));
    mgr
}

/// The production topology: the reaper and the poller are DIFFERENT processes.
///
/// Why: this is the defect the critic round caught. The single-manager test
/// below passes over it, because one manager's in-memory sidecar carries the
/// stamp from its own `resume_auto` straight into its own `record_death`. In
/// production those two calls are made by two processes over one file, and a
/// sidecar loaded once at construction leaves the daemon's
/// `last_auto_resume_at` permanently `None` — every death evaluates as `Reset`
/// and the breaker never trips.
/// What: `daemon` marks the runtime exited; `supervisor`, a SEPARATE manager
/// over the same `data_dir`, does the auto-resume. Only a sidecar that reloads
/// from disk on every read can carry the stamp between them.
/// Test: this is the test. RED at 0e357cfd8 — `daemon` never observes
/// `supervisor`'s stamp, so the loop runs forever and the final assertion that
/// the record is parked fails with `Some(Unexpected)`.
#[tokio::test]
async fn two_managers_over_one_data_dir_still_park_a_flapping_session() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (daemon, id) = seeded(&tmp, 3).await;
    let supervisor = attach(&tmp, 3).await;

    // Cycle 1: the first death follows no auto-resume at all, so it resets.
    let first = daemon
        .mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    assert_eq!(first.stop_cause, Some(StopCause::Unexpected));
    supervisor.resume_auto(&id).await.expect("auto-resume");

    // Cycles 2 and 3 build the streak across the process boundary.
    for cycle in 2..=3 {
        let r = daemon
            .mark_runtime_exited_stopped(&id)
            .await
            .expect("mark stopped");
        assert_eq!(
            r.stop_cause,
            Some(StopCause::Unexpected),
            "cycle {cycle} must still be resumable"
        );
        supervisor.resume_auto(&id).await.expect("auto-resume");
    }

    // Cycle 4 reaches the threshold — in the daemon, off a stamp the supervisor
    // wrote in the other process.
    let parked = daemon
        .mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    assert_eq!(
        parked.stop_cause,
        Some(StopCause::ResumeFlapping),
        "the breaker must trip when the two halves of the cycle run in different \
         processes — the only topology that exists in production (#6568)"
    );
    assert!(!parked.is_auto_resumable());

    // And the supervisor's own view of the record agrees, so it stops resuming.
    let seen_by_supervisor = supervisor.get(&id).await.expect("get");
    assert!(
        !seen_by_supervisor.is_auto_resumable(),
        "the process that does the resuming must be the one that sees the park"
    );
}

/// The headline regression. RED before the fix: every cycle wrote
/// `StopCause::Unexpected`, `is_auto_resumable` stayed true forever, and this
/// loop would never terminate the thrash — which is exactly the 2,128
/// resumes/48h the audit measured.
#[tokio::test]
async fn the_supervisor_parks_a_flapping_session_after_k_cycles() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id) = seeded(&tmp, 3).await;

    // The first death follows no auto-resume, so it resets and resumes.
    let first = one_cycle(&mgr, &id).await;
    assert_eq!(first.stop_cause, Some(StopCause::Unexpected));
    assert!(first.is_auto_resumable());

    // Two more fast deaths build the streak without parking.
    for cycle in 1..=2 {
        let r = one_cycle(&mgr, &id).await;
        assert_eq!(
            r.stop_cause,
            Some(StopCause::Unexpected),
            "cycle {cycle} must still be resumable"
        );
        assert!(r.is_auto_resumable(), "cycle {cycle}");
    }

    // The third fast death reaches the threshold.
    let parked = one_cycle(&mgr, &id).await;
    assert_eq!(
        parked.stop_cause,
        Some(StopCause::ResumeFlapping),
        "the breaker must trip at K consecutive fast deaths (#6568)"
    );
    assert!(
        !parked.is_auto_resumable(),
        "a parked session must be invisible to every automatic resume path"
    );

    // And it STAYS parked: the store's own record still refuses.
    let after = mgr.get(&id).await.expect("get");
    assert_eq!(after.stop_cause, Some(StopCause::ResumeFlapping));
    assert!(!after.is_auto_resumable());
}

/// The park must be operator-recoverable, or it is a trap rather than a
/// breaker. A manual `resume` clears both the cause and the streak.
#[tokio::test]
async fn an_operator_resume_forgives_the_streak() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id) = seeded(&tmp, 2).await;

    one_cycle(&mgr, &id).await; // reset + resume
    one_cycle(&mgr, &id).await; // streak 1, resumed
    let parked = mgr
        .mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    assert_eq!(parked.stop_cause, Some(StopCause::ResumeFlapping));

    // The operator fixes the cause and resumes by hand.
    let revived = mgr.resume(&id).await.expect("operator resume");
    assert_eq!(revived.state, ManagedSessionState::Active);
    assert_eq!(revived.stop_cause, None);

    // The next fast death must NOT re-park immediately — the streak was
    // forgiven, so the session gets its full budget back.
    let next = mgr
        .mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    assert_eq!(
        next.stop_cause,
        Some(StopCause::Unexpected),
        "an operator resume must restore the full budget, not one death of it"
    );
    assert!(next.is_auto_resumable());
}

/// The in-place reactivate is an operator action too, so it forgives the streak.
///
/// Why: `mark_reactivated` (#2023 C) is the bare-`tm` in-pane relaunch. It feeds
/// `record_death` through the same `mark_runtime_exited_stopped` the reaper
/// uses, so before this fix an operator relaunching repeatedly built the flap
/// streak with their own hands and got parked on the next ordinary exit.
/// Test: this is the test. RED before the fix: the streak survived the
/// reactivate and the fourth death parked the session.
#[tokio::test]
async fn an_in_place_reactivate_forgives_the_streak() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id) = seeded(&tmp, 2).await;

    // Build the streak to one short of the threshold.
    one_cycle(&mgr, &id).await; // reset + resume
    let counted = mgr
        .mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    assert_eq!(counted.stop_cause, Some(StopCause::Unexpected));

    // The operator relaunches in place rather than through `resume`.
    let revived = mgr.mark_reactivated(&id).await.expect("reactivate");
    assert_eq!(revived.state, ManagedSessionState::Active);
    assert_eq!(revived.stop_cause, None);

    let next = mgr
        .mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    assert_eq!(
        next.stop_cause,
        Some(StopCause::Unexpected),
        "an in-place reactivate must restore the full budget, like `resume` does"
    );
    assert!(next.is_auto_resumable());
}

/// A session that runs for longer than the window between deaths is a crashing
/// session, not a flapping one, and auto-resume must keep helping it.
#[tokio::test]
async fn a_session_that_dies_slowly_is_never_parked() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut mgr = SessionManager::new(tmp.path(), Arc::new(FakeNoopTmuxDriver))
        .await
        .expect("session manager");
    // A zero window means no death is ever "fast" — the slow-death case in the
    // limit, with no sleeping.
    mgr.set_resume_breaker_config(ResumeBreakerConfig {
        flap_window: Duration::from_secs(0),
        max_consecutive: 2,
        boot_grace: Duration::ZERO,
    });
    let mgr = Arc::new(mgr);
    assert!(mgr.install_relauncher(Arc::new(AlwaysRuns)));
    let ws = fixture_workspace(&tmp);
    let record = mgr
        .create("slow".into(), Some(ws.clone()), None, None, None, None)
        .await
        .expect("create");
    let id = record.id;
    mgr.set_workspace(&id, ws, ManagedSessionState::Active)
        .await
        .expect("set Active");

    // #14317: five cycles, because the death after the fifth automatic resume
    // parks by the total limit (`slow_deaths_are_parked_after_five_auto_resumes`).
    for cycle in 1..=5 {
        let r = one_cycle(&mgr, &id).await;
        assert_eq!(
            r.stop_cause,
            Some(StopCause::Unexpected),
            "cycle {cycle}: a slow death must never trip the 120 s streak"
        );
        assert!(r.is_auto_resumable(), "cycle {cycle}");
    }
}

/// #10356 (owner ruling D73): the cold-start storm must not spend the flap
/// budget.
///
/// Why: on 2026-10-27 every session flapped through boot and the breaker
/// parked them all after five cycles.
/// What: a manager inside a one-hour grace window runs six fast cycles with a
/// threshold of three. No cycle parks, and the counter is never written.
/// Test: this function IS the test.
#[tokio::test]
async fn deaths_inside_the_boot_grace_are_not_counted() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id) = seeded_with_grace(&tmp, 3, Duration::from_secs(3600)).await;
    assert!(mgr.in_resume_boot_grace().await);

    for cycle in 1..=6 {
        let r = one_cycle(&mgr, &id).await;
        assert_eq!(
            r.stop_cause,
            Some(StopCause::Unexpected),
            "cycle {cycle}: a death inside the boot grace must not park"
        );
    }
    let flap = mgr.resume_breaker.write().await.state_of(&id).await;
    assert_eq!(flap.consecutive, 0, "no grace death may count: {flap:?}");
}

/// #10356 failure path: the grace window must not hide a real flapper.
///
/// What: two cycles inside the grace window count nothing; once the window
/// ends, the next three fast deaths park the session at threshold three.
/// Test: this function IS the test.
#[tokio::test]
async fn a_flapper_is_still_parked_after_the_grace_window() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id) = seeded_with_grace(&tmp, 3, Duration::from_secs(3600)).await;
    for _ in 0..2 {
        one_cycle(&mgr, &id).await;
    }
    mgr.end_resume_boot_grace().await;
    assert!(!mgr.in_resume_boot_grace().await);

    for cycle in 1..=2 {
        let r = one_cycle(&mgr, &id).await;
        assert_eq!(r.stop_cause, Some(StopCause::Unexpected), "cycle {cycle}");
    }
    let parked = one_cycle(&mgr, &id).await;
    assert_eq!(
        parked.stop_cause,
        Some(StopCause::ResumeFlapping),
        "the third counted fast death after the grace window must park"
    );
}

/// Build a `Stopped` record carrying `cause`, through the real create path.
async fn stopped_record_with(
    dir: &tempfile::TempDir,
    cause: Option<StopCause>,
) -> super::SessionRecord {
    let mgr = SessionManager::new(dir.path(), Arc::new(FakeNoopTmuxDriver))
        .await
        .expect("session manager");
    let mut r = mgr
        .create(
            "cause".into(),
            Some(fixture_workspace(dir)),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    r.state = ManagedSessionState::Stopped;
    r.stop_cause = cause;
    r
}

/// `auto_resume` control-state semantics are untouched: the breaker expresses
/// itself through `stop_cause`, the same gate `Deliberate` already used, and it
/// never relabels a deliberately-stopped record as a breaker trip.
#[tokio::test]
async fn park_reason_is_set_only_for_a_flapping_record() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for cause in [
        None,
        Some(StopCause::Unexpected),
        Some(StopCause::Deliberate),
    ] {
        let r = stopped_record_with(&tmp, cause).await;
        assert!(
            r.auto_resume_park_reason().is_none(),
            "{cause:?} is not a breaker trip"
        );
    }

    let parked = stopped_record_with(&tmp, Some(StopCause::ResumeFlapping)).await;
    let reason = parked
        .auto_resume_park_reason()
        .expect("a flapping record must name its park reason");
    assert!(reason.contains("#6568"), "reason was: {reason}");
    assert!(
        reason.contains("tm session resume"),
        "the reason must tell an operator how to clear it: {reason}"
    );
}

/// #8838: a stop captures scrollback into `<workspace>/.trusty-mpm/`. A fixture
/// workspace of `/tmp` planted `/tmp/.trusty-mpm/` on every run, and every
/// temp-dir fixture under `/tmp` then resolved its project root to `/tmp`.
/// Test: this is the test. RED at 94a16fc27 — the path is under `/tmp`.
#[tokio::test]
async fn a_stopped_flap_session_writes_its_scrollback_inside_its_own_tempdir() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id) = seeded(&tmp, 3).await;

    let stopped = one_cycle(&mgr, &id).await;

    let written = stopped
        .scrollback_path
        .expect("the stop path captured scrollback");
    assert!(
        written.starts_with(tmp.path()),
        "scrollback escaped the fixture into a shared directory: {}",
        written.display()
    );
}

/// The wire shape every listing surface reads carries the reason (#6568).
#[tokio::test]
async fn summary_carries_the_resume_park_reason() {
    use crate::daemon::managed_routes::summary::record_to_summary;

    let tmp = tempfile::TempDir::new().expect("tempdir");

    let ordinary = stopped_record_with(&tmp, Some(StopCause::Unexpected)).await;
    assert!(record_to_summary(&ordinary).auto_resume_parked.is_none());

    let parked = stopped_record_with(&tmp, Some(StopCause::ResumeFlapping)).await;
    assert_eq!(
        record_to_summary(&parked).auto_resume_parked.as_deref(),
        parked.auto_resume_park_reason(),
        "the summary must not restate the reason in its own words"
    );
}

// -------------------------------------------------------------------------
// #14317: a total limit of 5 automatic resumes in 24 hours
// -------------------------------------------------------------------------

/// A relauncher that counts its calls and always reports a verified runtime.
#[derive(Default)]
struct CountingRuns(std::sync::atomic::AtomicUsize);

impl CountingRuns {
    fn calls(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl super::relaunch::RuntimeRelauncher for CountingRuns {
    async fn relaunch(&self, _record: &super::SessionRecord) -> Result<(), String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// A manager whose 120 s rule never fires, with one `Active` session.
///
/// Why (#14317): a zero flap window makes every death a slow one, so only the
/// total limit can park the session.
async fn slow_dying(
    dir: &tempfile::TempDir,
    boot_grace: Duration,
) -> (Arc<SessionManager>, ManagedSessionId, Arc<CountingRuns>) {
    let mut mgr = SessionManager::new(dir.path(), Arc::new(FakeNoopTmuxDriver))
        .await
        .expect("session manager");
    mgr.set_resume_breaker_config(ResumeBreakerConfig {
        flap_window: Duration::ZERO,
        max_consecutive: DEFAULT_MAX_CONSECUTIVE,
        boot_grace,
    });
    let mgr = Arc::new(mgr);
    let runs = Arc::new(CountingRuns::default());
    assert!(mgr.install_relauncher(runs.clone()));
    let ws = fixture_workspace(dir);
    let record = mgr
        .create(
            "slow-death".into(),
            Some(ws.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    mgr.set_workspace(&record.id, ws, ManagedSessionState::Active)
        .await
        .expect("set Active");
    (mgr, record.id, runs)
}

/// Run up to `max` cycles of death then automatic resume. Returns the cycle
/// and the record at the first death that leaves the session parked.
async fn until_parked(
    mgr: &Arc<SessionManager>,
    id: &ManagedSessionId,
    max: u32,
) -> Option<(u32, super::SessionRecord)> {
    for cycle in 1..=max {
        let stopped = mgr
            .mark_runtime_exited_stopped(id)
            .await
            .expect("mark stopped");
        if !stopped.is_auto_resumable() {
            return Some((cycle, stopped));
        }
        mgr.resume_auto(id).await.expect("auto-resume");
    }
    None
}

/// Set the record `Stopped` / `Unexpected` without asking the breaker, as
/// boot reconcile, adoption and the tmux route do.
async fn stop_without_the_breaker(mgr: &SessionManager, id: &ManagedSessionId) {
    let mut store = mgr.store.write().await;
    let mut record = store.cached_get(id).expect("record");
    record.state = ManagedSessionState::Stopped;
    record.stop_cause = Some(StopCause::Unexpected);
    store.upsert(record).await.expect("upsert");
}

/// #14317: a run that dies slowly after each resume is parked after five.
///
/// Test: this is the test. RED on main: no total is kept, so seven slow deaths
/// never park the session.
#[tokio::test]
async fn slow_deaths_are_parked_after_five_auto_resumes() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, runs) = slow_dying(&tmp, Duration::ZERO).await;

    let (cycle, parked) = until_parked(&mgr, &id, 7)
        .await
        .expect("seven slow deaths must park the session (#14317)");
    assert_eq!(runs.calls(), 5, "exactly five automatic resumes may run");
    assert_eq!(cycle, 6, "the death after the fifth resume parks");
    assert_eq!(parked.stop_cause, Some(StopCause::ResumeFlapping));
}

/// #14317: the limit holds on a path that sets `Stopped` without the breaker.
///
/// Test: this is the test. RED on main: `resume_auto` launches a sixth time.
#[tokio::test]
async fn a_sixth_resume_is_refused_after_boot_reconcile() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, runs) = slow_dying(&tmp, Duration::ZERO).await;
    for _ in 0..5 {
        stop_without_the_breaker(&mgr, &id).await;
        mgr.resume_auto(&id).await.expect("auto-resume");
    }
    assert_eq!(runs.calls(), 5);

    stop_without_the_breaker(&mgr, &id).await;
    assert!(
        mgr.resume_auto(&id).await.is_err(),
        "a sixth automatic resume in 24 h must be refused"
    );
    assert_eq!(runs.calls(), 5, "the refused resume must launch nothing");
    let after = mgr.get(&id).await.expect("get");
    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert_eq!(after.stop_cause, Some(StopCause::ResumeFlapping));
    assert!(!after.is_auto_resumable());
}

/// #14317: a corrupt counter file stops automatic resume and is never
/// overwritten; a hand resume still works.
///
/// Test: this is the test. RED on main: the corrupt file reads as empty and
/// the auto-resume launches, then overwrites the file.
#[tokio::test]
async fn a_corrupt_counter_file_refuses_auto_resume() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, runs) = slow_dying(&tmp, Duration::ZERO).await;
    mgr.mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    let path = tmp.path().join(ResumeBreakerStore::FILE_NAME);
    std::fs::write(&path, "{ not json").expect("write corrupt sidecar");

    assert!(mgr.resume_auto(&id).await.is_err());
    assert_eq!(runs.calls(), 0, "no launch without a readable counter");
    assert_eq!(
        mgr.get(&id).await.expect("get").state,
        ManagedSessionState::Stopped
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read sidecar"),
        "{ not json",
        "no write may replace a corrupt counter file"
    );

    let revived = mgr
        .resume(&id)
        .await
        .expect("a hand resume must still work");
    assert_eq!(revived.state, ManagedSessionState::Active);
    mgr.mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read sidecar"),
        "{ not json",
        "neither a hand resume nor a death may overwrite it"
    );
}

/// #14317: a counter that cannot be read or written stops automatic resume.
///
/// Test: this is the test. RED on main: the persist failure is logged and the
/// relaunch still runs.
#[tokio::test]
async fn an_unwritable_counter_file_refuses_auto_resume() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, runs) = slow_dying(&tmp, Duration::ZERO).await;
    mgr.mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    let path = tmp.path().join(ResumeBreakerStore::FILE_NAME);
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir(&path).expect("a directory where the counter file goes");

    assert!(mgr.resume_auto(&id).await.is_err());
    assert_eq!(
        runs.calls(),
        0,
        "no launch without a counter that can be kept"
    );
}

/// #14317: a counter that reads cleanly but cannot be written launches nothing.
///
/// What: a valid `{}` counter in a read-only directory, so the read passes
/// and the stamp's write fails. The manager's breaker is swapped for one over
/// that directory: a read-only session-manager directory would fail the
/// `sessions.json` write in `resume_inner` before the stamp is reached.
/// Test: this is the test. RED on main: the failed write is logged and the
/// relaunch still runs.
#[tokio::test]
async fn a_counter_that_cannot_be_written_refuses_auto_resume() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, runs) = slow_dying(&tmp, Duration::ZERO).await;
    mgr.mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    let counter_dir = tmp.path().join("read-only-counter");
    std::fs::create_dir(&counter_dir).expect("create the counter directory");
    let path = counter_dir.join(ResumeBreakerStore::FILE_NAME);
    std::fs::write(&path, "{}").expect("write a valid counter");
    *mgr.resume_breaker.write().await = ResumeBreakerStore::load(&counter_dir).await;

    let read_only = super::worktree_git_fixture::deny_writes(&counter_dir);
    let result = mgr.resume_auto(&id).await;
    drop(read_only);

    assert_eq!(
        runs.calls(),
        0,
        "a stamp that cannot be kept launches nothing"
    );
    match result {
        Err(super::manager::ManagedError::AutoResumeRecorded(alert)) => {
            assert!(alert.contains("cannot be written"), "{alert}");
            assert!(alert.contains("tm session resume"), "{alert}");
        }
        other => panic!("expected AutoResumeRecorded, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(&path).expect("read the counter"),
        "{}",
        "the counter file is left as it was"
    );
}

/// #14317: the refusal is visible and names the way out.
///
/// What: with a corrupt counter, the sweep resumes nothing and does not mark
/// the session errored; the refusal text names the file and the hand-resume
/// command.
/// Test: this is the test. RED on main: the sweep resumes the session.
#[tokio::test]
async fn a_refused_auto_resume_names_the_counter_file_and_the_hand_resume_command() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, runs) = slow_dying(&tmp, Duration::ZERO).await;
    mgr.mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    let before = mgr.get(&id).await.expect("get");
    std::fs::write(tmp.path().join(ResumeBreakerStore::FILE_NAME), "{ not json")
        .expect("write corrupt sidecar");

    let cfg = crate::supervisor::SupervisorConfig {
        auto_resume: true,
        classify_idle: false,
        ..crate::supervisor::SupervisorConfig::default()
    };
    let report = crate::supervisor::resume_sweep(&mgr, &cfg).await;
    assert!(report.resumed.is_empty(), "{report:?}");
    assert_eq!(runs.calls(), 0);
    let after = mgr.get(&id).await.expect("get");
    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert_eq!(after.task, before.task, "no error note on the task");

    let alert = mgr
        .resume_auto(&id)
        .await
        .expect_err("auto-resume must be refused")
        .to_string();
    assert!(alert.contains(ResumeBreakerStore::FILE_NAME), "{alert}");
    assert!(alert.contains("tm session resume"), "{alert}");
}

/// #14317: a park by the total limit says so, and how to clear it.
///
/// Test: this is the test. RED on main: the session is never parked.
#[tokio::test]
async fn a_slow_death_park_reason_names_the_total_limit() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, _runs) = slow_dying(&tmp, Duration::ZERO).await;
    let (_, parked) = until_parked(&mgr, &id, 7)
        .await
        .expect("parked by the total limit");
    let reason = parked
        .auto_resume_park_reason()
        .expect("a parked record names its reason");
    assert!(reason.contains("5 automatic resumes in 24 h"), "{reason}");
    assert!(reason.contains("tm session resume"), "{reason}");
}

/// #14317: the 24 h boundary, with the clock passed in.
///
/// What: eight automatic resumes six hours apart, each followed by a slow
/// death ten minutes later. At most four fall inside any 24 h, so no death
/// parks; if old resumes were kept, the fifth death would.
/// Test: this is the test. A control: it passes before and after the change.
#[tokio::test]
async fn resumes_older_than_24h_do_not_count() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let id = ManagedSessionId::new();
    let base = Utc::now() - TimeDelta::days(3);
    let mut store = ResumeBreakerStore::load(tmp.path()).await;
    for i in 0..8 {
        let resumed_at = base + TimeDelta::hours(6 * i);
        store
            .note_auto_resume(&id, resumed_at)
            .await
            .expect("stamp");
        let verdict = store
            .record_death(&id, &cfg(120, 5), resumed_at + TimeDelta::minutes(10))
            .await;
        assert_eq!(verdict, BreakerVerdict::Reset, "death {i}");
    }
}

/// #14317 with #10356: resumes inside the boot grace do not count.
///
/// Test: this is the test. A control: it passes before and after the change.
#[tokio::test]
async fn resumes_in_boot_grace_do_not_count() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, runs) = slow_dying(&tmp, Duration::from_secs(3600)).await;
    assert!(until_parked(&mgr, &id, 7).await.is_none(), "inside grace");
    mgr.end_resume_boot_grace().await;
    assert!(
        until_parked(&mgr, &id, 5).await.is_none(),
        "the seven resumes inside the grace must not count"
    );
    assert_eq!(runs.calls(), 12);
}

/// #14317: a hand resume sets the total back.
///
/// Test: this is the test. A control: it passes before and after the change.
#[tokio::test]
async fn a_hand_resume_resets_the_total() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, _runs) = slow_dying(&tmp, Duration::ZERO).await;
    assert!(until_parked(&mgr, &id, 4).await.is_none());
    mgr.mark_runtime_exited_stopped(&id)
        .await
        .expect("mark stopped");
    mgr.resume(&id).await.expect("hand resume");
    assert!(
        until_parked(&mgr, &id, 5).await.is_none(),
        "a hand resume must give the session its full total back"
    );
}

/// #14317: a finished run sets the total back.
///
/// Test: this is the test. RED on main: `__run-finished` leaves the counter.
#[tokio::test]
async fn a_finished_run_resets_the_total() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mgr, id, _runs) = slow_dying(&tmp, Duration::ZERO).await;
    assert!(until_parked(&mgr, &id, 4).await.is_none());
    let outcome = super::run_finished::record_run_finished(tmp.path(), &id.to_string(), 0)
        .await
        .expect("run finished");
    assert_eq!(outcome, super::run_finished::RunFinished::Recorded);
    assert_eq!(
        mgr.resume_breaker.write().await.state_of(&id).await,
        FlapState::default(),
        "a finished run must clear the session's counter"
    );
}

/// #14317: the run-finished writer must not erase the daemon's counted resume.
///
/// Why: `tm __run-finished` and the daemon are two processes that both
/// reload, change and rewrite `resume-breaker.json`. A writer that rewrites a
/// map it read before the other's write erases that write, and a lost counted
/// resume lets a sixth automatic resume run inside 24 hours.
/// What: writer A (the run-finished reset, `note_operator_resume`) reloads and
/// then pauses before its write. Writer B (the daemon, `note_auto_resume`)
/// runs a whole counted resume of another session. Then A writes. A writer
/// that reports success must find its change on disk. With the counter lock,
/// A holds the lock through its pause, so B cannot take it and refuses.
/// Test: this is the test. RED without the lock: B reports success and A's
/// write erases B's counted resume.
#[tokio::test]
async fn two_counter_writers_do_not_lose_a_counted_resume_14317() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (finished, resumed) = (ManagedSessionId::new(), ManagedSessionId::new());
    let now = Utc::now();
    let mut seed = ResumeBreakerStore::load(tmp.path()).await;
    seed.note_auto_resume(&finished, now)
        .await
        .expect("seed row");

    let mut run_finished = ResumeBreakerStore::load(tmp.path()).await;
    let mut daemon = ResumeBreakerStore::load(tmp.path()).await;
    let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
    let (go_tx, go_rx) = tokio::sync::oneshot::channel();
    run_finished.pause_before_persist = Some((reached_tx, go_rx));
    let writer_a = tokio::spawn(async move {
        run_finished.note_operator_resume(&finished).await;
    });
    reached_rx.await.expect("writer A reached its write");

    // Writer A has reloaded and not yet written.
    let b = daemon.note_auto_resume(&resumed, now).await;
    go_tx.send(()).expect("writer A still waits");
    writer_a.await.expect("writer A finished");

    let mut disk = ResumeBreakerStore::load(tmp.path()).await;
    assert_eq!(
        disk.state_of(&finished).await,
        FlapState::default(),
        "writer A's reset must be on disk"
    );
    match b {
        Ok(()) => assert_eq!(
            counted_resumes(&disk.state_of(&resumed).await, now),
            1,
            "writer B reported its counted resume written, and writer A's older map erased it"
        ),
        Err(alert) => assert!(
            alert.contains("lock"),
            "writer B may only refuse because writer A held the lock: {alert}"
        ),
    }
}
