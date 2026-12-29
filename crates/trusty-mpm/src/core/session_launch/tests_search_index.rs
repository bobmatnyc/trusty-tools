//! The session start opens its project's trusty-search index and asks for
//! nothing else (#14528).
//!
//! Why: a launch used to create a missing index and reindex an old, empty or
//! unreadable one, so starting a session could start a full rebuild.
//! What: drives the real `open_session_index_reporting` against a mock daemon
//! that records every method, one row per index state.
//! Test: this is the test module.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::tempdir;

use super::search_index::{LaunchIndex, open_session_index_reporting, session_index_root};
use super::tests::EnvVarGuard;
use crate::uds_mock::{MockFuture, RpcError};
use trusty_common::search_rpc::{
    METHOD_INDEX_STATUS, METHOD_INDEXES_LIST, METHOD_PROJECT_OPEN, TRUSTY_SEARCH_SOCKET_ENV,
};

/// One method's canned answer.
type Reply = Result<Value, RpcError>;

/// Every `(method, params)` the mock daemon was asked, in order.
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A mock daemon with discovery pointed at it and the #4255 suppression lifted.
///
/// Lifting it is safe: the socket override names this test's own daemon, never
/// the operator's. Callers are `#[serial]`, as the env vars are process-global.
struct Rig {
    calls: Calls,
    _daemon: crate::uds_mock::BlockingMockDaemon,
    _env: [EnvVarGuard; 3],
    _dirs: [tempfile::TempDir; 2],
}

impl Rig {
    fn new(answer: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let (data, sockets) = (tempdir().unwrap(), tempdir().unwrap());
        let socket = sockets.path().join("s.sock");
        let calls = Calls::default();
        let log = Arc::clone(&calls);
        let handler = move |method: &str, params: Value| -> MockFuture {
            log.lock().unwrap().push((method.to_string(), params));
            let reply = answer(method);
            Box::pin(async move { reply })
        };
        let daemon = crate::uds_mock::spawn_blocking_at(socket.clone(), handler);
        let env = [
            EnvVarGuard::set(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV, data.path()),
            EnvVarGuard::set_str(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1"),
            EnvVarGuard::set_str(TRUSTY_SEARCH_SOCKET_ENV, &socket.to_string_lossy()),
        ];
        Self {
            calls,
            _daemon: daemon,
            _env: env,
            _dirs: [data, sockets],
        }
    }

    fn methods(&self) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls.iter().map(|(method, _)| method.clone()).collect()
    }
}

/// A git-rooted project directory.
fn project() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    dir
}

fn hours_ago(hours: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339()
}

fn status(chunks: u64, hours: i64) -> Value {
    json!({ "chunk_count": chunks, "status": "ready", "last_indexed": hours_ago(hours) })
}

fn opened(root: &Path, status: Value) -> Value {
    json!({ "index_id": "demo", "root_path": root, "loaded": true, "status": status })
}

/// Why: rules 1 and 2 — whatever the state, the only call is one open naming
/// this project's root, and every state but a ready one is reported.
/// Test: this test, one row per state. On the old code the first method sent is
/// `search.index.create`, then a reindex.
#[test]
#[serial_test::serial]
fn a_session_start_only_opens_its_own_index() {
    let project = project();
    let root = project.path();
    let nested = root.join("crates/inner");
    std::fs::create_dir_all(&nested).unwrap();
    let missing = RpcError::new(-32004, "project_not_indexed")
        .with_data(json!({ "error": "project_not_indexed" }));
    let failed = json!({
        "index_id": "demo", "root_path": root, "status_error": { "status": 500 },
    });
    // (case, reply, pinned id, text the notice must hold)
    let rows: Vec<(&str, Reply, Option<&str>, Option<&str>)> = vec![
        (
            "two hours old",
            Ok(opened(root, status(9, 2))),
            Some("demo"),
            None,
        ),
        ("missing", Err(missing), None, Some("has no search index")),
        (
            "empty",
            Ok(opened(root, status(0, 1))),
            Some("demo"),
            Some("is empty"),
        ),
        (
            "stale",
            Ok(opened(root, status(9, 72))),
            Some("demo"),
            Some("may be stale"),
        ),
        (
            "status failure",
            Ok(failed),
            Some("demo"),
            Some("status could not be read"),
        ),
        (
            "daemon fault",
            Err(RpcError::new(-32603, "disk full")),
            None,
            Some("disk full"),
        ),
        (
            "another root",
            Ok(opened(Path::new("/nonexistent/other"), status(9, 1))),
            None,
            Some("another root"),
        ),
    ];
    for (case, reply, id, want) in rows {
        let rig = Rig::new(move |_| reply.clone());
        let index = open_session_index_reporting(&nested);
        assert_eq!(rig.methods(), [METHOD_PROJECT_OPEN], "{case}");
        let params = rig.calls.lock().unwrap()[0].1.clone();
        assert_eq!(params, json!({ "root": root }), "{case}: only its own root");
        assert_eq!(index.id.as_deref(), id, "{case}");
        match (want, index.problem) {
            (None, None) => {}
            (Some(want), Some(text)) => assert!(text.contains(want), "{case}: {text}"),
            (_, other) => panic!("{case}: unexpected notice {other:?}"),
        }
    }
}

/// Why: #14528 — with Tantivy a cold start is normal, so it is told and not
/// warned; a failed word index is warned.
/// Test: this test.
#[test]
#[serial_test::serial]
fn a_loading_word_search_is_told_and_never_warned_14528() {
    let project = project();
    let root = project.path();
    for (words, told) in [("opening", true), ("failed", false)] {
        let mut body = status(9, 1);
        body["lexical_engine"] = json!("tantivy");
        body["lexical_state"] = json!(words);
        let answer = opened(root, body);
        let _rig = Rig::new(move |_| Ok(answer.clone()));
        let index = open_session_index_reporting(root);
        assert_eq!(index.notice.is_some(), told, "{words}: {index:?}");
        assert_eq!(index.problem.is_none(), told, "{words}: {index:?}");
        assert_eq!(index.id.as_deref(), Some("demo"), "{words}");
    }
}

/// Why: rule 1 — a session outside any project must not fall back to some
/// index, so there is no root to ask about.
/// Test: this test. A registered checkout with no `.git` is still a project.
#[test]
#[serial_test::serial]
fn a_directory_with_no_project_sends_nothing() {
    let plain = tempdir().unwrap();
    let registry = tempdir().unwrap();
    assert_eq!(session_index_root(plain.path(), registry.path()), None);
    assert_eq!(session_index_root(Path::new("/"), registry.path()), None);
    let known = project();
    assert_eq!(
        session_index_root(known.path(), registry.path()).as_deref(),
        Some(known.path())
    );

    let rig = Rig::new(|_| Ok(json!({})));
    let index = open_session_index_reporting(plain.path());
    assert_eq!(index, LaunchIndex::default());
    assert!(rig.methods().is_empty(), "{:?}", rig.methods());
}

/// Why: rule 6 — `prepare_session` and `session_mcp_env` both open the index,
/// and two sessions can start at once; none of them may queue work. The daemon
/// side of "one load" is `concurrent_opens_load_once_and_queue_nothing` in
/// trusty-search.
/// Test: this test.
#[test]
#[serial_test::serial]
fn concurrent_session_starts_send_only_opens() {
    let project = project();
    let root = project.path().to_path_buf();
    let answer = opened(&root, status(9, 2));
    let rig = Rig::new(move |_| Ok(answer.clone()));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let index = open_session_index_reporting(&root);
                assert_eq!(index.id.as_deref(), Some("demo"));
            });
        }
    });
    assert_eq!(rig.methods(), [METHOD_PROJECT_OPEN; 4]);
}

/// Why: rule 4 — a daemon without the open call queues a reindex on an ensure
/// or an unpark, so it is only read.
/// Test: this test.
#[test]
#[serial_test::serial]
fn an_older_daemon_is_only_read_at_session_start() {
    let project = project();
    let root = project.path().to_path_buf();
    let listed = root.clone();
    let rig = Rig::new(move |method| match method {
        METHOD_INDEXES_LIST => Ok(json!({ "indexes": [
            { "id": "other", "root_path": "/nonexistent/other" },
            { "id": "demo", "root_path": listed },
        ] })),
        METHOD_INDEX_STATUS => Ok(status(0, 72)),
        _ => Err(RpcError::new(-32601, "method not found")),
    });
    let index = open_session_index_reporting(&root);
    assert_eq!(index.id.as_deref(), Some("demo"));
    assert!(index.problem.is_some_and(|p| p.contains("is empty")));
    assert_eq!(
        rig.methods(),
        [
            METHOD_PROJECT_OPEN,
            METHOD_INDEXES_LIST,
            METHOD_INDEX_STATUS
        ]
    );
}

/// Why: a daemon that is down must be reported, and the session still starts.
/// Test: this test.
#[test]
#[serial_test::serial]
fn a_session_start_with_no_daemon_pins_nothing_and_says_so() {
    let project = project();
    let gone = tempdir().unwrap();
    let socket = gone.path().join("absent.sock");
    let _env = [
        EnvVarGuard::set_str(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1"),
        EnvVarGuard::set_str(TRUSTY_SEARCH_SOCKET_ENV, &socket.to_string_lossy()),
    ];
    let index = open_session_index_reporting(project.path());
    assert_eq!(index.id, None);
    assert!(index.problem.is_some_and(|p| p.contains("not running")));
}
