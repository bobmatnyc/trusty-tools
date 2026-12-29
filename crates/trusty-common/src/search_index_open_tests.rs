//! Tests for the load-only open (#14528), against a mock daemon that records
//! every method it is asked.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{ProjectIndexReport, ProjectIndexState, open_blocking, open_project_index};
use crate::search_rpc::{METHOD_INDEX_STATUS, METHOD_INDEXES_LIST, METHOD_PROJECT_OPEN};
use crate::uds_mock::{self, MockFuture, RpcError};

type Reply = Result<Value, RpcError>;

/// Open `root` against a daemon answering through `answer`; the report and the
/// methods the daemon saw, in order.
fn open_against(
    root: &Path,
    answer: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> (ProjectIndexReport, Vec<String>) {
    let dir = tempfile::tempdir().expect("socket dir");
    let socket = dir.path().join("s.sock");
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&seen);
    let daemon = uds_mock::spawn_blocking_at(socket.clone(), move |method, _| -> MockFuture {
        log.lock().expect("log").push(method.to_string());
        let reply = answer(method);
        Box::pin(async move { reply })
    });
    let report = open_blocking(&socket, root);
    drop(daemon);
    let calls = seen.lock().expect("log").clone();
    (report, calls)
}

fn hours_ago(hours: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339()
}

fn status(chunks: u64, state: &str, hours: i64) -> Value {
    json!({ "chunk_count": chunks, "status": state, "last_indexed": hours_ago(hours) })
}

fn opened(root: &Path, status: Value) -> Value {
    json!({ "index_id": "demo", "root_path": root, "loaded": true, "status": status })
}

/// Why: rules 1 and 3 — the open is the only call whatever the state, and each
/// state that is not ready is named with its reason.
/// Test: this test, one row per state.
#[test]
fn each_index_state_is_reported_and_nothing_is_queued() {
    let tmp = tempfile::tempdir().expect("root");
    let root = tmp.path().to_path_buf();
    let refusal = |code, error: &str, id: Option<&str>| -> Reply {
        let data = json!({ "error": error, "index_id": id });
        Err(RpcError::new(code, error).with_data(data))
    };
    let ok = |s: Value| -> Reply { Ok(opened(&root, s)) };
    let no_status = json!({ "index_id": "demo", "root_path": root, "status_error": "io" });
    let mut no_date = status(9, "ready", 1);
    no_date["last_indexed"] = Value::Null;
    let mut no_count = status(9, "ready", 1);
    no_count["chunk_count"] = Value::Null;
    let mut unopened = status(9, "ready", 1);
    unopened["corpus_open_failure"] = json!({ "kind": "format" });
    // (case, reply, id pinned, the text the problem must hold)
    let rows: Vec<(&str, Reply, bool, Option<&str>)> = vec![
        ("two hours old", ok(status(9, "ready", 2)), true, None),
        ("being refreshed", ok(status(9, "indexing", 2)), true, None),
        (
            "three days old",
            ok(status(9, "ready", 72)),
            true,
            Some("72 hours ago"),
        ),
        (
            "degraded",
            ok(status(9, "degraded", 1)),
            true,
            Some("degraded"),
        ),
        (
            "no state",
            ok(json!({ "chunk_count": 9 })),
            true,
            Some("unknown"),
        ),
        ("no date", ok(no_date), true, Some("time could not be read")),
        ("empty", ok(status(0, "ready", 1)), true, Some("is empty")),
        (
            "first build",
            ok(status(0, "indexing", 1)),
            true,
            Some("build is running"),
        ),
        ("no count", ok(no_count), true, Some("chunk count")),
        ("corpus unreadable", ok(unopened), true, Some("stored data")),
        (
            "status unreadable",
            Ok(no_status),
            true,
            Some("status could not be read"),
        ),
        ("no id", Ok(json!({})), false, Some("without an index id")),
        (
            "missing",
            refusal(-32004, "project_not_indexed", None),
            false,
            Some("has no search index"),
        ),
        (
            "loading",
            refusal(-32002, "index_loading", Some("demo")),
            true,
            Some("index_loading"),
        ),
        (
            "parked by an operator",
            refusal(-32009, "index_parked", Some("demo")),
            true,
            Some("trusty-search project unpark demo"),
        ),
    ];
    for (case, reply, pinned, want) in rows {
        let (report, calls) = open_against(&root, move |_| reply.clone());
        assert_eq!(calls, [METHOD_PROJECT_OPEN], "{case}");
        assert_eq!(report.index_id.is_some(), pinned, "{case}: {report:?}");
        match (want, report.problem()) {
            (None, None) => assert_eq!(report.state, ProjectIndexState::Ready, "{case}"),
            (Some(want), Some(text)) => assert!(text.contains(want), "{case}: {text}"),
            (_, other) => panic!("{case}: unexpected {other:?}"),
        }
    }
}

/// Why: #14528 — an open can answer while the Tantivy files are still opened or
/// rebuilt. That is told without a warning; only a fault or a give-up warns.
/// What: one row per word state; the id stays pinned in every one, and a stale
/// index still warns while its words load.
/// Test: this test.
#[test]
fn a_loading_word_search_is_told_and_a_fault_is_warned_14528() {
    let tmp = tempfile::tempdir().expect("root");
    let root = tmp.path().to_path_buf();
    // (engine, word state, hours old, ready, told, warned)
    let rows = [
        ("tantivy", Some("ready"), 1, true, false, false),
        ("memory", None, 1, true, false, false),
        ("tantivy", Some("opening"), 1, false, true, false),
        ("tantivy", Some("rebuilding"), 1, false, true, false),
        ("tantivy", Some("opening"), 72, false, false, true),
        ("tantivy", Some("failed"), 1, false, false, true),
        ("tantivy", Some("closed"), 1, false, false, true),
        ("tantivy", None, 1, false, false, true),
    ];
    for (engine, words, hours, ready, told, warned) in rows {
        let mut body = status(9, "ready", hours);
        body["lexical_engine"] = json!(engine);
        if let Some(words) = words {
            body["lexical_state"] = json!(words);
        }
        let reply = opened(&root, body);
        let (report, _) = open_against(&root, move |_| Ok(reply.clone()));
        let case = format!("{engine} {words:?} {hours} h: {report:?}");
        assert_eq!(report.state == ProjectIndexState::Ready, ready, "{case}");
        assert_eq!(report.notice().is_some(), told, "{case}");
        assert_eq!(report.problem().is_some(), warned, "{case}");
        assert_eq!(report.index_id.as_deref(), Some("demo"), "{case}");
    }
}

/// Why: rule 4 — an unpark or an ensure sent to an older daemon queues a
/// reindex, so only its list and status may be asked.
/// Test: this test.
#[test]
fn an_older_daemon_is_only_read() {
    let tmp = tempfile::tempdir().expect("root");
    let root = tmp.path().to_path_buf();
    let run = |listed: PathBuf, state: Reply| {
        open_against(&root, move |method| match method {
            METHOD_INDEXES_LIST => {
                Ok(json!({ "indexes": [{ "id": "demo", "root_path": listed }] }))
            }
            METHOD_INDEX_STATUS => state.clone(),
            _ => Err(RpcError::new(-32601, "method not found")),
        })
    };
    let read = [
        METHOD_PROJECT_OPEN,
        METHOD_INDEXES_LIST,
        METHOD_INDEX_STATUS,
    ];

    let (report, calls) = run(root.clone(), Ok(status(9, "ready", 2)));
    assert!(!report.opened, "an older daemon loads nothing for a read");
    assert_eq!(report.state, ProjectIndexState::Ready);
    assert_eq!(report.index_id.as_deref(), Some("demo"));
    assert_eq!(calls, read);

    let (report, calls) = run(root.clone(), Err(RpcError::new(-32603, "boom")));
    let text = report.problem().expect("reported");
    assert!(text.contains("boom"), "{text}");
    assert_eq!(calls, read);

    let (report, calls) = run(PathBuf::from("/nonexistent/other"), Ok(json!({})));
    assert_eq!(report.state, ProjectIndexState::NotListed);
    assert_eq!(
        report.index_id, None,
        "another project's index is never named"
    );
    assert_eq!(calls, read[..2]);
}

/// Why: an operator's park must be told apart from a missing index on an older
/// daemon too, or a new worktree would create an index over it (#14528).
/// What: its list gives each park row a reason. A decommission park, a park row
/// whose reason is null and another root's park stay `NotListed`.
/// Test: this test.
#[test]
fn an_older_daemon_reports_an_operator_park() {
    let tmp = tempfile::tempdir().expect("root");
    let root = tmp.path().to_path_buf();
    let elsewhere = PathBuf::from("/nonexistent/other");
    let rows = [
        (&root, Some("operator"), true),
        (&root, Some("worktree"), true),
        (&root, Some("decommissioned"), false),
        (&root, None, false),
        (&elsewhere, Some("operator"), false),
    ];
    for (at, reason, parked) in rows {
        let row = json!({ "id": "demo", "root_path": at, "parked": true, "reason": reason });
        let (report, calls) = open_against(&root, move |method| match method {
            METHOD_INDEXES_LIST => Ok(json!({ "indexes": [], "parked": [row.clone()] })),
            _ => Err(RpcError::new(-32601, "method not found")),
        });
        assert_eq!(calls, [METHOD_PROJECT_OPEN, METHOD_INDEXES_LIST]);
        let want = match (parked, reason) {
            (true, Some(reason)) => ProjectIndexState::Parked(reason.to_string()),
            _ => ProjectIndexState::NotListed,
        };
        assert_eq!(report.state, want, "{at:?} {reason:?}");
        let text = report.problem().expect("reported");
        assert_eq!(text.contains("project unpark demo"), parked, "{text}");
    }
}

/// Why: a registered index that is only unloaded was reported as `NotListed`
/// without its id, so the session stayed unpinned (#14528).
/// What: the rows have the shape `parked_registrations` sends, and
/// `with_map_parked` for a park. Only a complete row at the session's own root
/// counts; the daemon is only read, and the state is no problem to report.
/// Test: this test.
#[test]
fn an_older_daemon_names_the_unloaded_index_of_this_root_14528() {
    let tmp = tempfile::tempdir().expect("root");
    let root = tmp.path().to_path_buf();
    let unloaded = json!({ "id": "demo", "root_path": root, "root_state": "present" });
    let with = |key: &str, value: Value| {
        let mut row = unloaded.clone();
        row[key] = value;
        row
    };
    let without = |key: &str| {
        let mut row = unloaded.clone();
        row.as_object_mut().expect("row").remove(key);
        row
    };
    let mut decommissioned = with("reason", json!("decommissioned"));
    decommissioned["parked"] = json!(true);
    let rows = [
        ("unloaded", unloaded.clone(), true),
        ("decommissioned", decommissioned, false),
        ("parked, no reason", with("parked", json!(true)), false),
        ("null reason", with("reason", Value::Null), false),
        ("reason not a text", with("reason", json!(7)), false),
        ("no id", without("id"), false),
        ("empty id", with("id", json!("")), false),
        ("id not a text", with("id", json!(7)), false),
        ("no root", without("root_path"), false),
        ("no root state", without("root_state"), false),
        ("root gone", with("root_state", json!("orphaned")), false),
        (
            "another root",
            with("root_path", json!("/nonexistent/other")),
            false,
        ),
        ("not an object", json!("demo"), false),
    ];
    for (case, row, named) in rows {
        let (report, calls) = open_against(&root, move |method| match method {
            METHOD_INDEXES_LIST => Ok(json!({ "indexes": [], "parked": [row.clone()] })),
            _ => Err(RpcError::new(-32601, "method not found")),
        });
        let want = named.then_some("demo");
        assert_eq!(report.index_id.as_deref(), want, "{case}: {report:?}");
        assert_eq!(report.problem().is_none(), named, "{case}: {report:?}");
        assert_eq!(calls, [METHOD_PROJECT_OPEN, METHOD_INDEXES_LIST], "{case}");
        assert!(!report.opened, "{case}: a read loads nothing");
    }
}

/// Why: an unrelated project's index must never be pinned or named as this
/// project's.
/// Test: this test.
#[test]
fn an_answer_for_another_root_is_not_pinned() {
    let tmp = tempfile::tempdir().expect("root");
    let answer = opened(Path::new("/nonexistent/other"), status(9, "ready", 1));
    let (report, _) = open_against(tmp.path(), move |_| Ok(answer.clone()));
    assert_eq!(report.index_id, None);
    assert!(report.problem().is_some_and(|p| p.contains("another root")));
}

/// Why: #4255 — a test process must not reach the operator's daemon.
/// Test: this test.
#[test]
fn an_open_sends_nothing_from_a_test_process() {
    let _guard = crate::data_dir::ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let report = open_project_index(Path::new("/nonexistent/demo"));
    assert_eq!(report.state, ProjectIndexState::SkippedUnderTest);
    assert_eq!(report.problem(), None);
}
