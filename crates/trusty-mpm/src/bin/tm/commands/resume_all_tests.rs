//! Tests for `tm sessions resume --all` (#10329): selection, the dry run,
//! failure aggregation, rendering, and the clap surface. No daemon runs.

use clap::Parser;
use trusty_mpm::client::ManagedSessionSummary;
use trusty_mpm::session_manager::SessionKind;

use super::*;
use crate::cli::{Cli, Command, SessionAction};

/// A managed session as the daemon's list endpoint reports it.
fn session(name: &str, state: &str) -> ManagedSessionSummary {
    serde_json::from_value(serde_json::json!({
        "id": format!("{name}-id"),
        "name": name,
        "state": state,
    }))
    .expect("a minimal summary deserializes")
}

/// Records every session it is asked to resume. Fails the names in `fail`,
/// reports the names in `live` as already live and those in `terminal` as
/// tombstones; restarts the rest.
#[derive(Default)]
struct FakeResumer {
    calls: Vec<String>,
    fail: Vec<&'static str>,
    live: Vec<&'static str>,
    terminal: Vec<&'static str>,
}

impl Resumer for FakeResumer {
    async fn resume(&mut self, session: &ManagedSessionSummary) -> anyhow::Result<DaemonResume> {
        let name = session.name.as_str();
        self.calls.push(name.to_owned());
        if self.fail.contains(&name) {
            anyhow::bail!("daemon returned 422: workspace missing");
        }
        if self.live.contains(&name) {
            return Ok(DaemonResume::Live);
        }
        if self.terminal.contains(&name) {
            return Ok(DaemonResume::Terminal);
        }
        Ok(DaemonResume::Restarted(Box::new(session.clone())))
    }
}

fn skip(reason: &str) -> Option<Selection> {
    Some(Selection::Skip(reason.to_owned()))
}

#[test]
fn select_resumes_stopped_and_errored_and_skips_live() {
    assert_eq!(select(&session("a", "stopped")), Some(Selection::Resume));
    assert_eq!(select(&session("a", "errored")), Some(Selection::Resume));
    assert_eq!(select(&session("a", "active")), skip("live"));
    assert_eq!(select(&session("a", "provisioning")), skip("live"));
    // A zombie: the daemon displays it stopped; its persisted state is active.
    let mut zombie = session("z", "stopped");
    zombie.persisted_state = Some("active".into());
    assert_eq!(select(&zombie), Some(Selection::Resume));
}

#[test]
fn select_skips_architect_and_fails_unresumable_and_unknown() {
    let mut architect = session("tm-architect", "stopped");
    architect.kind = Some(SessionKind::Architect);
    assert!(matches!(select(&architect), Some(Selection::Skip(r)) if r.contains("fleet relaunch")));
    let mut gone = session("gone", "errored");
    gone.unresumable = true;
    assert_eq!(
        select(&gone),
        Some(Selection::Fail("workspace gone".into()))
    );
    assert_eq!(
        select(&session("odd", "hibernating")),
        Some(Selection::Fail("unknown state hibernating".into()))
    );
}

#[test]
fn select_omits_tombstones() {
    assert_eq!(select(&session("a", "decommissioned")), None);
    assert_eq!(select(&session("a", "deleted")), None);
    let mut deleted = session("a", "stopped");
    deleted.deleted = true;
    assert_eq!(select(&deleted), None);
}

#[tokio::test]
async fn run_dry_run_issues_no_resume() {
    let sessions = [session("one", "stopped"), session("two", "active")];
    let mut fake = FakeResumer::default();
    let rows = run(&sessions, true, &mut fake).await;
    assert!(fake.calls.is_empty(), "dry run resumed {:?}", fake.calls);
    let lines: Vec<String> = rows.iter().map(render).collect();
    assert_eq!(
        lines,
        [
            "would resume one (was stopped)",
            "skipped two: live (active)"
        ]
    );
}

#[tokio::test]
async fn run_continues_past_a_failed_session() {
    let sessions = [
        session("one", "stopped"),
        session("bad", "stopped"),
        session("live", "active"),
        session("three", "errored"),
        session("old", "decommissioned"),
    ];
    let mut fake = FakeResumer {
        fail: vec!["bad"],
        ..Default::default()
    };
    let rows = run(&sessions, false, &mut fake).await;
    assert_eq!(fake.calls, ["one", "bad", "three"]);
    let lines: Vec<String> = rows.iter().map(render).collect();
    assert_eq!(
        lines,
        [
            "resumed one (was stopped)",
            "failed bad (was stopped): daemon returned 422: workspace missing",
            "skipped live: live (active)",
            "resumed three (was errored)",
        ]
    );
    assert!(verdict(&rows).is_err());
}

/// The `Live` and `Terminal` results of a resume read as skips and do not
/// fail the run.
#[tokio::test]
async fn run_reports_live_and_terminal_results_as_skipped() {
    let sessions = [session("raced", "stopped"), session("gone", "errored")];
    let mut fake = FakeResumer {
        live: vec!["raced"],
        terminal: vec!["gone"],
        ..Default::default()
    };
    let rows = run(&sessions, false, &mut fake).await;
    assert_eq!(fake.calls, ["raced", "gone"]);
    let lines: Vec<String> = rows.iter().map(render).collect();
    assert_eq!(
        lines,
        [
            "skipped raced: live (stopped)",
            "skipped gone: decommissioned (errored)",
        ]
    );
    assert!(verdict(&rows).is_ok());
}

#[test]
fn render_names_each_outcome() {
    let row = |outcome| Row {
        name: "s".into(),
        prior: "errored".into(),
        outcome,
    };
    assert_eq!(render(&row(Outcome::Resumed)), "resumed s (was errored)");
    assert_eq!(
        render(&row(Outcome::WouldResume)),
        "would resume s (was errored)"
    );
    assert_eq!(
        render(&row(Outcome::Skipped("live".into()))),
        "skipped s: live (errored)"
    );
    assert_eq!(
        render(&row(Outcome::Failed("boom".into()))),
        "failed s (was errored): boom"
    );
}

#[test]
fn verdict_fails_only_when_a_row_failed() {
    let row = |outcome| Row {
        name: "s".into(),
        prior: "stopped".into(),
        outcome,
    };
    assert!(verdict(&[]).is_ok(), "an empty set exits 0");
    assert!(verdict(&[row(Outcome::Resumed), row(Outcome::Skipped("live".into()))]).is_ok());
    let err = verdict(&[row(Outcome::Resumed), row(Outcome::Failed("x".into()))])
        .expect_err("a failed row fails the command");
    assert_eq!(err.to_string(), "1 session(s) failed to resume");
}

/// `tm sessions resume --all [--dry-run]`; an id with `--all`, neither, or
/// `--dry-run` without `--all` is a parse error.
#[test]
fn cli_parses_sessions_resume_all() {
    let parse = |argv: &[&str]| Cli::try_parse_from(argv);
    match parse(&["tm", "sessions", "resume", "--all", "--dry-run"])
        .unwrap()
        .command
        .unwrap()
    {
        Command::Sessions {
            action:
                SessionAction::Resume {
                    id_or_name,
                    all,
                    dry_run,
                },
        } => {
            assert_eq!(id_or_name, None);
            assert!(all && dry_run);
        }
        other => panic!("expected sessions resume --all, got {other:?}"),
    }
    assert!(matches!(
        parse(&["tm", "sessions", "resume", "abc"])
            .unwrap()
            .command
            .unwrap(),
        Command::Sessions {
            action: SessionAction::Resume {
                all: false,
                dry_run: false,
                ..
            }
        }
    ));
    for argv in [
        vec!["tm", "sessions", "resume"],
        vec!["tm", "sessions", "resume", "abc", "--all"],
        vec!["tm", "sessions", "resume", "abc", "--dry-run"],
        vec!["tm", "sessions", "resume", "--dry-run"],
    ] {
        assert!(parse(&argv).is_err(), "{argv:?} must not parse");
    }
}

/// #10329 (ar-A00): a session whose workspace is gone is a failure, and is
/// never sent to the daemon.
#[tokio::test]
async fn run_fails_an_unresumable_session_without_resuming_it() {
    let mut gone = session("gone", "stopped");
    gone.unresumable = true;
    let mut fake = FakeResumer::default();
    let rows = run(&[gone], false, &mut fake).await;
    assert!(fake.calls.is_empty(), "resumed {:?}", fake.calls);
    assert_eq!(
        render(&rows[0]),
        "failed gone (was stopped): workspace gone"
    );
    assert!(
        verdict(&rows).is_err(),
        "an unresumable session fails the run"
    );
}

/// #10329 (ar-A00): a state outside the known set is a failure, and is never
/// sent to the daemon.
#[tokio::test]
async fn run_fails_an_unknown_state_without_resuming_it() {
    let mut fake = FakeResumer::default();
    let rows = run(&[session("odd", "hibernating")], false, &mut fake).await;
    assert!(fake.calls.is_empty(), "resumed {:?}", fake.calls);
    assert_eq!(
        render(&rows[0]),
        "failed odd (was hibernating): unknown state hibernating"
    );
    assert!(verdict(&rows).is_err(), "an unknown state fails the run");
}
