//! #12294 W3e-3: the meta_il half of `test_meta_due.py`, ported, and the port's lock bound.
//!
//! The Python tests drive `meta_due.step`, which calls `meta_il.ensure`,
//! `update` and `tasks`; `meta_due` is not part of this port. Each test
//! here keeps the Python name and checks what that test reads back through
//! `meta_il.tasks`, with the calls `meta_due` makes for that scenario.

use std::time::Duration;

use trusty_architect::FakeClock;
use trusty_architect::il::store::{Paths, lock, resolve};
use trusty_architect::il::{Json, Where};
use trusty_architect::metail::{MetaError, ensure, tasks, update};

/// `reg.epoch("2026-11-21T12:00:00Z")`.
const T0: f64 = 1_795_262_400.0;

fn job(jid: &str, owner: &str) -> Json {
    let text = format!(
        r#"{{"id": "{jid}", "title": "Job {jid}", "owner": "{owner}", "schedule": {{"cron": "0 6 * * *"}}, "enabled": true,
        "daily_cap": 0, "check": {{"artifact": {{"type": "stamp", "max_age_h": 30}}, "runner": "skill x"}}, "managed_by": "meta_due"}}"#
    );
    Json::parse(&text).expect("job")
}

struct World {
    _dir: tempfile::TempDir,
    at: Where,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let at = Where {
            project: dir.path().join("local/meta/il"),
            ..Where::default()
        };
        Self { _dir: dir, at }
    }

    fn task(&self, jid: &str) -> Json {
        tasks(&self.at)
            .into_iter()
            .find(|(k, _)| k == jid)
            .map(|(_, t)| t)
            .expect("task")
    }
}

#[test]
fn test_due_triggers_architect_alert_and_sets_il_fields() {
    let (w, clock) = (World::new(), FakeClock::new(T0));
    assert_eq!(
        ensure(
            &w.at,
            &[job("M01", "architect")],
            "2026-11-21T12:00:00Z",
            &clock
        )
        .expect("ensure"),
        1
    );
    let fields = [
        ("last_triggered", "2026-11-21T12:00:00Z".into()),
        ("next_due", "2026-11-22T06:00:00Z".into()),
    ];
    update(&w.at, "M01", &fields, &clock).expect("update");
    let t = w.task("M01");
    assert_eq!(t.s("last_triggered"), "2026-11-21T12:00:00Z");
    assert_eq!(t.s("next_due"), "2026-11-22T06:00:00Z");
    assert_eq!(t.s("every"), "cron 0 6 * * *");
}

#[test]
fn test_fresh_output_sets_last_ok_and_no_trigger() {
    let (w, clock) = (World::new(), FakeClock::new(T0));
    ensure(
        &w.at,
        &[job("M01", "architect")],
        "2026-11-21T12:00:00Z",
        &clock,
    )
    .expect("ensure");
    update(
        &w.at,
        "M01",
        &[
            ("last_ok", "2026-11-21T11:00:00Z".into()),
            ("misses", Json::Int(0)),
        ],
        &clock,
    )
    .expect("update");
    let t = w.task("M01");
    assert_eq!(
        (t.s("last_ok"), t.i("misses")),
        ("2026-11-21T11:00:00Z", Some(0))
    );
    assert_eq!(t.get("last_triggered"), Some(&Json::Null));
}

#[test]
fn test_escalates_once_per_miss_streak() {
    let (w, clock) = (World::new(), FakeClock::new(T0));
    ensure(
        &w.at,
        &[job("M01", "architect")],
        "2026-11-21T12:00:00Z",
        &clock,
    )
    .expect("ensure");
    update(
        &w.at,
        "M01",
        &[("misses", Json::Int(4)), ("alerted", Json::Bool(true))],
        &clock,
    )
    .expect("update");
    assert_eq!(w.task("M01").i("misses"), Some(4));
    update(
        &w.at,
        "M01",
        &[("misses", Json::Int(0)), ("alerted", Json::Bool(false))],
        &clock,
    )
    .expect("update");
    let t = w.task("M01");
    assert_eq!(
        (t.i("misses"), t.get("alerted")),
        (Some(0), Some(&Json::Bool(false)))
    );
}

#[test]
fn test_pm_entry_relays_with_marker_and_waits_when_busy() {
    let (w, clock) = (World::new(), FakeClock::new(T0));
    let n = ensure(
        &w.at,
        &[job("M02", "pm:tm-x"), job("M03", "pm:tm-busy")],
        "2026-11-21T12:00:00Z",
        &clock,
    )
    .expect("ensure");
    assert_eq!(n, 2);
    update(
        &w.at,
        "M02",
        &[("last_triggered", "2026-11-21T12:00:00Z".into())],
        &clock,
    )
    .expect("update");
    assert_eq!(w.task("M03").get("last_triggered"), Some(&Json::Null));
    assert_eq!(w.task("M02").s("to"), "pm:tm-x");
}

#[test]
fn test_dry_run_writes_nothing() {
    let w = World::new();
    assert!(tasks(&w.at).is_empty());
    assert!(!w.at.project.exists());
}

/// Why: the script waits for the datg lock forever; a stuck writer would hang the due check.
/// What: #12294: departure: a lock held past `LOCK_WAIT` fails `update` as a
/// `DatgError` and writes nothing.
/// Test: this test.
#[test]
fn a_held_ledger_lock_fails_the_write_after_its_bound() {
    let (w, clock) = (World::new(), FakeClock::new(T0));
    ensure(
        &w.at,
        &[job("M01", "architect")],
        "2026-11-21T12:00:00Z",
        &clock,
    )
    .expect("ensure");
    let paths: Paths = resolve(&w.at).expect("paths");
    let before = std::fs::read_to_string(&paths.state).expect("state");
    let held = lock(&paths, Duration::ZERO).expect("lock");
    let err = update(&w.at, "M01", &[("misses", Json::Int(1))], &clock).expect_err("held");
    assert!(matches!(err, MetaError::Il(_)), "{err}");
    assert_eq!(err.class(), "DatgError");
    assert_eq!(
        std::fs::read_to_string(&paths.state).expect("state"),
        before
    );
    drop(held);
}

/// Why: a field outside the IL meta fields must never land on the task.
/// What: `update` refuses it before the lock, naming the sorted bad fields.
/// Test: this test.
#[test]
fn update_refuses_a_field_outside_fields() {
    let (w, clock) = (World::new(), FakeClock::new(T0));
    let err = update(&w.at, "M01", &[("title", "x".into())], &clock).expect_err("refused");
    assert_eq!(
        (err.class(), err.to_string().as_str()),
        ("KeyError", "not an IL meta field: ['title']")
    );
    assert!(!w.at.project.exists());
}
