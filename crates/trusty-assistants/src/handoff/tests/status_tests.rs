//! `ta handoff --status|--result` against fakes at the target boundary
//! (#12797).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::json;

use super::super::approvals::{escaped_json, propose};
use super::super::clients::ToolAnswer;
use super::super::status::{
    EXIT_NO_RESULT, LedgerState, LiveState, StatusArgs, StatusMode, StatusQuery, StatusReport,
    TargetReader, decode_tc_status, decode_tm_state, has_no_result, parse_status_args,
    render_result, status,
};
use super::super::{Clients, HandoffArgs, HandoffError, Target, handoff, parse_args};
use super::{FakeArchitect, FakeTc, FakeTm, home};
use crate::assistants::AssistantHome;
use crate::handoff::resolve;

/// A target that answers from a map and records every read.
#[derive(Default)]
struct FakeReader {
    answers: Mutex<HashMap<String, Result<LiveState, String>>>,
    reads: Mutex<Vec<(Target, String)>>,
}

impl FakeReader {
    fn answer(&self, handle: &str, live: Result<LiveState, String>) {
        self.answers
            .lock()
            .expect("answers")
            .insert(handle.to_string(), live);
    }

    fn reads(&self) -> Vec<(Target, String)> {
        self.reads.lock().expect("reads").clone()
    }
}

#[async_trait]
impl TargetReader for FakeReader {
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String> {
        self.reads
            .lock()
            .expect("reads")
            .push((target, handle.to_string()));
        self.answers
            .lock()
            .expect("answers")
            .get(handle)
            .cloned()
            .unwrap_or_else(|| Err(format!("no answer for {handle}")))
    }
}

fn live(state: &str, finished: Option<bool>, output: Option<&str>) -> LiveState {
    LiveState {
        state: state.into(),
        finished,
        output: output.map(str::to_string),
    }
}

/// Hand `build it` to the fake tc under `key`; returns the handle.
async fn dispatch_tc(home: &AssistantHome, tc: &FakeTc, key: &str) -> String {
    let (tm, architect) = (FakeTm::default(), FakeArchitect::default());
    let args = HandoffArgs {
        instance: "izzie".into(),
        target: Target::Tc,
        key: Some(key.into()),
        task: "build it".into(),
    };
    let clients = Clients {
        tm: &tm,
        tc,
        architect: &architect,
    };
    handoff(home, &args, clients).await.expect("handoff").handle
}

/// Every file under `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("read file");
                out.insert(path, bytes);
            }
        }
    }
    out
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

/// Why: AC1 — `--status` shows each key's ledger record and, once
/// dispatched, the target's live state; it calls no dispatch and changes no
/// byte under the instance home.
/// Test: itself.
#[tokio::test]
async fn status_reads_both_ledgers_and_changes_no_byte() {
    let (_root, home) = home();
    let project = tempfile::tempdir().expect("project");
    let config = format!(
        "id = \"assistant\"\nproject_dir = \"{}\"\n",
        project.path().display()
    );
    std::fs::write(home.config_path(), config).expect("config");
    let tc = FakeTc::default();
    let handle = dispatch_tc(&home, &tc, "k1").await;
    resolve(&home, "k1", None).await.expect("resolve");
    propose(&home, Some(home.path()), Target::Tm, Some("p1"), "plan it")
        .await
        .expect("propose");
    let reader = FakeReader::default();
    reader.answer(&handle, Ok(live("running", Some(false), None)));
    let before = tree(home.path());

    let k1 = status(&home, &StatusQuery::Key("k1".into()), &reader)
        .await
        .expect("k1");
    assert_eq!(
        (
            k1.key.as_deref(),
            k1.target,
            k1.ledger,
            k1.handle.as_deref()
        ),
        (
            Some("k1"),
            Target::Tc,
            Some(LedgerState::Dispatched),
            Some(handle.as_str())
        )
    );
    assert_eq!(
        (k1.state.as_deref(), k1.finished),
        (Some("running"), Some(false))
    );
    assert!(k1.resolved_at.is_some());
    let p1 = status(&home, &StatusQuery::Key("p1".into()), &reader)
        .await
        .expect("p1");
    assert_eq!(
        (p1.target, p1.ledger, p1.handle, p1.state),
        (Target::Tm, Some(LedgerState::Proposed), None, None)
    );

    assert_eq!(reader.reads(), vec![(Target::Tc, handle)]);
    assert_eq!(tc.seen().len(), 1, "no second dispatch");
    assert_eq!(tree(home.path()), before, "no byte changed");
}

/// Why: AC2 — an unknown key is a plain error, and asking creates no ledger.
/// Test: itself.
#[tokio::test]
async fn an_unknown_key_is_refused_and_creates_no_file() {
    let (_root, home) = home();
    let reader = FakeReader::default();
    let err = status(&home, &StatusQuery::Key("nope".into()), &reader)
        .await
        .expect_err("unknown");
    assert!(
        matches!(&err, HandoffError::UnknownKey { key } if key == "nope"),
        "{err:?}"
    );
    assert!(
        err.to_string().starts_with("no handoff with key `nope`"),
        "{err}"
    );
    assert!(!home.stores_dir().exists());
    assert!(reader.reads().is_empty());
}

/// Why: AC4 — an existing tm or tc session is read by id, with no ledger.
/// Test: itself.
#[tokio::test]
async fn a_session_id_is_read_without_any_ledger() {
    let (_root, home) = home();
    let reader = FakeReader::default();
    reader.answer("tm-9", Ok(live("active", None, None)));
    let query = StatusQuery::Session {
        target: Target::Tm,
        id: "tm-9".into(),
    };
    let report = status(&home, &query, &reader).await.expect("session");
    assert_eq!(
        (
            report.key.as_ref(),
            report.ledger.as_ref(),
            report.handle.as_deref()
        ),
        (None, None, Some("tm-9"))
    );
    assert_eq!(reader.reads(), vec![(Target::Tm, "tm-9".to_string())]);
    let line = escaped_json(&report).expect("json");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).expect("parse"),
        json!({"target": "tm", "handle": "tm-9", "state": "active"})
    );
    assert_eq!(
        render_result(&report),
        "result unavailable: tm reports no per-task output\nstate: active\n"
    );
    assert!(!home.stores_dir().exists());
}

/// Why: a target that cannot be read is reported plainly, never an error.
/// Test: itself.
#[tokio::test]
async fn an_unreadable_target_is_reported_not_raised() {
    let (_root, home) = home();
    let tc = FakeTc::default();
    dispatch_tc(&home, &tc, "k1").await;
    let reader = FakeReader::default();
    let report = status(&home, &StatusQuery::Key("k1".into()), &reader)
        .await
        .expect("status");
    assert_eq!(report.state, None);
    assert_eq!(
        report.state_unavailable.as_deref(),
        Some("no answer for tc-1")
    );
    assert_eq!(
        render_result(&report),
        "state unavailable: no answer for tc-1\n"
    );
}

fn report(ledger: LedgerState, handle: Option<&str>, live: Option<LiveState>) -> StatusReport {
    StatusReport {
        key: Some("k".into()),
        target: Target::Tc,
        ledger: Some(ledger),
        handle: handle.map(str::to_string),
        resolved_at: None,
        state: live.as_ref().map(|l| l.state.clone()),
        finished: live.as_ref().and_then(|l| l.finished),
        state_unavailable: None,
        note: None,
        output: live.and_then(|l| l.output),
    }
}

/// Why: AC2 — `--result` prints the output once finished, else exactly
/// `not finished` with the state, escaped for the terminal.
/// Test: itself.
#[test]
fn result_prints_the_output_or_not_finished() {
    use LedgerState::{Dispatched, Proposed};
    let running = Some(live("running", Some(false), None));
    let done = Some(live("finished", Some(true), Some("changed 2 files")));
    let quiet = Some(live("finished", Some(true), None));
    let hidden = Some(live("finished", Some(true), Some("ok\u{202e}evil")));
    let cases = [
        (
            report(Dispatched, Some("h"), running),
            "not finished\nstate: running\n",
        ),
        (report(Dispatched, Some("h"), done), "changed 2 files\n"),
        (
            report(Dispatched, Some("h"), quiet),
            "finished; the target recorded no output\nstate: finished\n",
        ),
        (
            report(Proposed, None, None),
            "not finished\nstate: proposed\n",
        ),
    ];
    for (r, want) in cases {
        assert_eq!(render_result(&r), want, "{r:?}");
    }
    let shown = render_result(&report(Dispatched, Some("h"), hidden));
    assert!(!shown.contains('\u{202e}'), "{shown:?}");
}

/// Why: the command line — a key, or `--session <id> --to tm|tc`.
/// Test: itself.
#[test]
fn status_and_result_arguments_parse() {
    let ok = |words: &[&str]| parse_status_args(&args(words)).expect("parse");
    assert_eq!(
        ok(&["izzie", "--status", "k1"]),
        StatusArgs {
            instance: "izzie".into(),
            mode: StatusMode::Status,
            query: StatusQuery::Key("k1".into()),
        }
    );
    let session = |target, id: &str| StatusQuery::Session {
        target,
        id: id.into(),
    };
    let r = ok(&["izzie", "--result", "--session", "s1", "--to", "tc"]);
    assert_eq!(
        (r.mode, r.query),
        (StatusMode::Result, session(Target::Tc, "s1"))
    );
    let r = ok(&["izzie", "--status", "--to", "tm", "--session", "s2"]);
    assert_eq!(r.query, session(Target::Tm, "s2"));

    for words in [
        &["izzie", "--status"][..],
        &["izzie", "--status", "a", "b"],
        &["izzie", "--status", "--session"],
        &["izzie", "--status", "--session", "s", "--to", "architect"],
        &["izzie", "--status", "--session", "s", "--session", "t"],
        &["izzie", "--status", "--session", "", "--to", "tc"],
    ] {
        let err = parse_status_args(&args(words)).expect_err("usage");
        assert!(matches!(err, HandoffError::Usage), "{words:?}: {err:?}");
    }
    let err = parse_status_args(&args(&[
        "izzie",
        "--status",
        "--session",
        "s",
        "--to",
        "tx",
    ]))
    .expect_err("target");
    assert!(matches!(err, HandoffError::UnknownTarget(t) if t == "tx"));
}

/// Why: the two read-only target answers decode to a state; tm's pane text
/// is never carried, and only a finished tc run has output.
/// Test: itself.
#[test]
fn target_answers_decode() {
    let tc = |v| decode_tc_status(&v);
    assert_eq!(
        tc(json!({"status": "running", "result": {"summary": "x"}})),
        Ok(live("running", Some(false), None))
    );
    assert_eq!(
        tc(json!({"status": "finished", "result": {"summary": "changed 2 files"}})),
        Ok(live("finished", Some(true), Some("changed 2 files")))
    );
    assert_eq!(
        tc(json!({"status": "failed"})),
        Ok(live("failed", Some(true), None))
    );
    assert!(tc(json!({})).is_err());

    let pane = json!({"state": "active", "raw_pane": "pane text", "runtime_active": true});
    assert_eq!(
        decode_tm_state(ToolAnswer::Json(pane)),
        Ok(live("active", None, None))
    );
    let gone = decode_tm_state(ToolAnswer::Error("session not found: x".into()));
    assert!(gone.expect_err("gone").contains("session not found"));
    assert!(decode_tm_state(ToolAnswer::Json(serde_json::Value::Null)).is_err());
}

/// Why: #12797 — a status, result, session or resolve word anywhere after
/// the instance and before `--` never starts a task: `ta handoff` refuses
/// it, `task.run` is never called and no ledger byte changes. #13604: after
/// `--` it is task text (`args_tests`).
/// Test: itself.
#[tokio::test]
async fn a_reordered_status_request_dispatches_nothing() {
    let (_root, home) = home();
    let forms: [(&[&str], &str); 7] = [
        (&["izzie", "--to", "tc", "--status", "k1"], "--status"),
        (&["izzie", "--to", "tc", "--result", "k1"], "--result"),
        (
            &["izzie", "--key", "k9", "--to", "tc", "--status", "k1"],
            "--status",
        ),
        (&["izzie", "--to", "tc", "--session", "s1"], "--session"),
        (&["izzie", "--to", "tc", "--resolve", "k1"], "--resolve"),
        (&["izzie", "--to=tc", "--result=k1"], "--result"),
        (
            &["izzie", "--to", "tc", "build", "it", "--status", "k1"],
            "--status",
        ),
    ];
    let (tm, tc, architect) = (
        FakeTm::default(),
        FakeTc::default(),
        FakeArchitect::default(),
    );
    let before = tree(home.path());
    for (words, flag) in forms {
        // The `ta handoff` path in `cli.rs`: parse, then hand off.
        let outcome = match parse_args(&args(words)) {
            Ok(parsed) => {
                let clients = Clients {
                    tm: &tm,
                    tc: &tc,
                    architect: &architect,
                };
                handoff(&home, &parsed, clients).await.map(|r| r.handle)
            }
            Err(e) => Err(e),
        };
        let err = outcome.expect_err("refused, never dispatched");
        assert!(err.to_string().contains(flag), "{words:?}: {err}");
    }
    assert_eq!(tc.seen(), Vec::new(), "task.run never called");
    assert_eq!(tm.seen(), Vec::new(), "tm never called");
    assert_eq!(tree(home.path()), before, "no ledger byte changed");
}

/// Why: #12797 — `--result` reports a declined, failed, cancelled or
/// outcome_unknown handoff, or an unknown tcode status word, as that state:
/// never as a result and never as `not finished`.
/// Test: itself.
#[test]
fn result_reports_an_ended_or_unknown_state_as_that_state() {
    use LedgerState::{Declined, Dispatched, Failed, OutcomeUnknown};
    let decoded = |v| decode_tc_status(&v).ok();
    let ended = |word: &str| report(Dispatched, Some("h"), Some(live(word, Some(true), None)));
    let cases = [
        (report(Declined, None, None), "no result\nstate: declined\n"),
        (report(Failed, None, None), "no result\nstate: failed\n"),
        (
            report(OutcomeUnknown, None, None),
            "no result\nstate: outcome_unknown\n",
        ),
        (
            report(
                Dispatched,
                Some("h"),
                Some(live("failed", Some(true), Some("boom"))),
            ),
            "no result\nstate: failed\n",
        ),
        (ended("cancelled"), "no result\nstate: cancelled\n"),
        (
            report(
                Dispatched,
                Some("h"),
                decoded(json!({"status": "cancelled", "result": {"summary": "half done"}})),
            ),
            "no result\nstate: cancelled\n",
        ),
        (
            report(
                Dispatched,
                Some("h"),
                decoded(json!({"status": "paused", "result": {"summary": "x"}})),
            ),
            "unknown state\nstate: paused\n",
        ),
        (
            report(Dispatched, Some("h"), Some(live("paused", None, None))),
            "unknown state\nstate: paused\n",
        ),
    ];
    for (r, want) in cases {
        assert_eq!(render_result(&r), want, "{r:?}");
    }
}

/// Why: #12797 — only a `finished` tc run carries a result; a failed run's
/// summary is not one, and an unknown status word is not finished.
/// Test: itself.
#[test]
fn a_failed_or_unknown_tc_status_carries_no_result() {
    let tc = |v| decode_tc_status(&v);
    assert_eq!(
        tc(json!({"status": "failed", "result": {"summary": "boom"}})),
        Ok(live("failed", Some(true), None))
    );
    assert_eq!(
        tc(json!({"status": "turn_cap_exceeded", "result": {"summary": "partial"}})),
        Ok(live("turn_cap_exceeded", Some(true), None))
    );
    assert_eq!(
        tc(json!({"status": "paused", "result": {"summary": "x"}})),
        Ok(live("paused", None, None))
    );
}

/// Why: #12797 — `--result` exits `EXIT_NO_RESULT` for a state that holds
/// no result, and not for a result, pending work, tm or an unreadable target
/// (which exits `EXIT_STATE_UNAVAILABLE`, #13604).
/// Test: itself.
#[test]
fn only_a_result_or_pending_work_exits_zero() {
    use LedgerState::{Declined, Dispatched, Failed, OutcomeUnknown, Proposed};
    assert_ne!(EXIT_NO_RESULT, 0);
    let at = |l: LiveState| report(Dispatched, Some("h"), Some(l));
    for r in [
        report(Declined, None, None),
        report(Failed, None, None),
        report(OutcomeUnknown, None, None),
        at(live("cancelled", Some(true), None)),
        at(live("paused", None, None)),
    ] {
        assert!(has_no_result(&r), "{r:?}");
    }
    let mut unreadable = report(Dispatched, Some("h"), None);
    unreadable.state_unavailable = Some("tcode is down".into());
    // #13604: an unknown outcome tcode cannot confirm is unread, not `no result`.
    let mut unconfirmed = report(OutcomeUnknown, None, None);
    unconfirmed.state_unavailable = Some("tcode is down".into());
    let mut tm = at(live("active", None, None));
    tm.target = Target::Tm;
    for r in [
        report(Proposed, None, None),
        at(live("running", Some(false), None)),
        at(live("finished", Some(true), Some("changed 2 files"))),
        unreadable,
        unconfirmed,
        tm,
    ] {
        assert!(!has_no_result(&r), "{r:?}");
    }
}
