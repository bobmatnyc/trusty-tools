//! `search.project.ensure` from tm's side (#10531).
//!
//! Why: registration must hand the daemon exactly the wire shape it expects,
//! read an overlap refusal's index id, and treat a dead daemon as a fact to log.
//! Test: this module.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use super::{
    EnsureOutcome, Registration, RunningEnsure, ensure_call, first_index, first_index_notice, plan,
    problem, settled,
};
use crate::project::Project;
use crate::secret_source::test_env::EnvVarGuard;
use crate::uds_mock::{self, MockFuture, MockUdsDaemon, RpcError};
use trusty_common::search_rpc::{METHOD_INDEXES_LIST, METHOD_PROJECT_ENSURE, METHOD_PROJECT_OPEN};

const T: Duration = Duration::from_secs(5);

/// A trusty-search stand-in that keeps which roots have an index (#14528).
///
/// What: an open of an unknown root is `project_not_indexed`; an ensure creates
/// the root's index and queues a build only when there was none, as the daemon
/// does. Every other method is an error, so a test sees it.
pub(crate) struct FakeSearch {
    pub(crate) daemon: MockUdsDaemon,
    /// `(method, root)` of every call.
    calls: Arc<Mutex<Vec<(String, String)>>>,
    builds: Arc<Mutex<usize>>,
}

impl FakeSearch {
    pub(crate) async fn start(indexed: &[&Path]) -> Self {
        let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let builds: Arc<Mutex<usize>> = Arc::default();
        let roots: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(
            indexed.iter().map(|p| p.to_path_buf()).collect(),
        ));
        let (log, count) = (Arc::clone(&calls), Arc::clone(&builds));
        let daemon = uds_mock::spawn(move |method, params| -> MockFuture {
            let root = params["root"].as_str().unwrap_or_default().to_string();
            log.lock()
                .expect("lock")
                .push((method.to_string(), root.clone()));
            let mut roots = roots.lock().expect("lock");
            let answer = match method {
                METHOD_PROJECT_OPEN if roots.contains(Path::new(&root)) => Ok(json!({
                    "index_id": "idx", "root_path": root, "loaded": true,
                    "status": {
                        "status": "ready", "chunk_count": 9,
                        "last_indexed": chrono::Utc::now().to_rfc3339(),
                    },
                })),
                METHOD_PROJECT_OPEN => Err(RpcError::new(-32004, "no index at this root")
                    .with_data(json!({ "error": "project_not_indexed" }))),
                METHOD_PROJECT_ENSURE => {
                    let created = roots.insert(PathBuf::from(&root));
                    if created {
                        *count.lock().expect("lock") += 1;
                    }
                    Ok(json!({
                        "index_id": "idx", "created": created, "reindex_queued": created,
                    }))
                }
                other => Err(RpcError::new(-32601, format!("unexpected {other}"))),
            };
            Box::pin(async move { answer })
        })
        .await;
        Self {
            daemon,
            calls,
            builds,
        }
    }

    /// Point this process's search client here and lift the test-process and
    /// host-state gates. The caller is `#[serial]`.
    pub(crate) fn point_here(&self) -> [EnvVarGuard; 3] {
        [
            EnvVarGuard::set(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1"),
            EnvVarGuard::set(crate::core::host_state_gate::ALLOW_HOST_STATE_ENV, "1"),
            EnvVarGuard::set(
                trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
                self.daemon.socket(),
            ),
        ]
    }

    /// How many first builds were queued.
    pub(crate) fn builds(&self) -> usize {
        *self.builds.lock().expect("lock")
    }

    /// Every `(method, root)` asked so far.
    pub(crate) fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().expect("lock").clone()
    }

    /// Wait up to 5 s for `n` calls: a session start does not wait for its own.
    pub(crate) async fn until_calls(&self, n: usize) {
        for _ in 0..100 {
            if self.calls().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{n} calls expected, got {:?}", self.calls());
    }
}

/// Why: #14528 — the first index is built at registration, once, and an index
/// that exists is never rebuilt.
/// Test: this test. On the old code the repeat with an existing index sends an
/// ensure, not an open.
#[tokio::test]
async fn a_first_registration_builds_once_and_a_repeat_builds_nothing_14528() {
    let root = Path::new("/work/demo");
    let search = FakeSearch::start(&[]).await;
    let socket = search.daemon.socket();
    let first = first_index(socket, "o/demo", "demo", root, Registration::New).await;
    assert_eq!(
        first,
        EnsureOutcome::Ensured {
            index_id: "idx".into(),
            created: true
        }
    );
    // A repeat, then a new row for a root whose index already exists.
    for by in [Registration::Repeat, Registration::New] {
        let again = first_index(socket, "o/demo", "demo", root, by).await;
        assert_eq!(again, EnsureOutcome::Reported { problem: None }, "{by:?}");
    }
    assert_eq!(search.builds(), 1);
    let ensures = search.calls();
    let ensures = ensures.iter().filter(|(m, _)| m == METHOD_PROJECT_ENSURE);
    assert_eq!(ensures.count(), 1, "an existing index is only opened");
}

/// Why: #14528 — two registrations at once give one index and one build. The
/// daemon arbitrates: `concurrent_ensures_for_one_root_create_and_reindex_once`
/// in trusty-search.
/// Test: this test.
#[tokio::test]
async fn concurrent_first_registrations_build_once_14528() {
    let root = Path::new("/work/demo");
    let search = FakeSearch::start(&[]).await;
    let socket = search.daemon.socket();
    let call = || first_index(socket, "o/demo", "demo", root, Registration::New);
    let (a, b, c) = tokio::join!(call(), call(), call());
    for out in [a, b, c] {
        assert_eq!(problem(&out, root), None, "{out:?}");
    }
    assert_eq!(search.builds(), 1);
}

/// Why: #14528 — a project tm already knows gets a report, not a build.
/// Test: this test.
#[tokio::test]
async fn a_registered_project_without_an_index_is_reported_not_built_14528() {
    let root = Path::new("/work/demo");
    let search = FakeSearch::start(&[]).await;
    let out = first_index(
        search.daemon.socket(),
        "o/demo",
        "demo",
        root,
        Registration::Repeat,
    )
    .await;
    let told = problem(&out, root).expect("a missing index is reported");
    assert!(
        told.contains("no search index") && told.contains("`trusty-search index /work/demo`"),
        "{told}"
    );
    assert_eq!(search.builds(), 0);
}

/// Why: #14528 — an operator's park survives every session start, while a user
/// who registers the project still gets its index back, as before.
/// Test: this test.
#[tokio::test]
async fn only_a_users_registration_ends_an_operator_park_14528() {
    let root = Path::new("/work/demo");
    for (by, ends) in [
        (Registration::SessionStart, false),
        (Registration::New, true),
        (Registration::Repeat, true),
    ] {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = Arc::clone(&seen);
        let daemon = uds_mock::spawn(move |method, _| -> MockFuture {
            log.lock().expect("lock").push(method.to_string());
            let answer = if method == METHOD_PROJECT_OPEN {
                Err(RpcError::new(-32009, "parked").with_data(json!({
                    "error": "index_parked", "index_id": "idx", "reason": "operator",
                })))
            } else {
                Ok(json!({ "index_id": "idx", "created": false, "unparked": true }))
            };
            Box::pin(async move { answer })
        })
        .await;

        let out = first_index(daemon.socket(), "o/demo", "demo", root, by).await;

        let ensured = seen
            .lock()
            .expect("lock")
            .iter()
            .any(|m| m == METHOD_PROJECT_ENSURE);
        assert_eq!(ensured, ends, "{by:?}");
        let told = problem(&out, root).unwrap_or_default();
        let fix = told.contains("`trusty-search project unpark idx`");
        assert_eq!(fix, !ends, "{by:?}: {told}");
    }
}

/// Why: #14528 — an index that is registered but not loaded exists, so a
/// daemon with no open call must not be asked to ensure it: that queues a
/// reindex.
/// Test: this test.
#[tokio::test]
async fn a_first_registration_leaves_an_unloaded_index_alone_14528() {
    let dir = tempfile::tempdir().expect("root");
    let root = dir.path();
    for by in [
        Registration::New,
        Registration::SessionStart,
        Registration::Repeat,
    ] {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = Arc::clone(&seen);
        let row = json!({ "id": "idx", "root_path": root, "root_state": "present" });
        let daemon = uds_mock::spawn(move |method, _| -> MockFuture {
            log.lock().expect("lock").push(method.to_string());
            let answer = if method == METHOD_INDEXES_LIST {
                Ok(json!({ "indexes": [], "parked": [row.clone()] }))
            } else {
                Err(RpcError::new(-32601, "method not found"))
            };
            Box::pin(async move { answer })
        })
        .await;

        let out = first_index(daemon.socket(), "o/demo", "demo", root, by).await;

        assert_eq!(out, EnsureOutcome::Reported { problem: None }, "{by:?}");
        let seen = seen.lock().expect("lock").clone();
        assert_eq!(seen, [METHOD_PROJECT_OPEN, METHOD_INDEXES_LIST], "{by:?}");
    }
}

/// Why: #14528 — a new row that cannot be read back must not read as "index
/// queued".
/// Test: this test.
#[tokio::test]
async fn a_new_row_that_cannot_be_read_is_reported_14528() {
    let root = tempfile::tempdir().expect("root");
    let told = first_index_notice(root.path(), "demo").await;
    assert!(
        told.as_deref()
            .is_some_and(|t| t.contains("demo") && t.contains("no search index was asked for")),
        "{told:?}"
    );
}

fn project(repo_url: &str, key: Option<&str>) -> Project {
    Project {
        name: "demo".into(),
        repo_url: repo_url.into(),
        default_branch: "main".into(),
        stack_hint: None,
        tags: vec![],
        description: None,
        gh_user: None,
        gh_account: None,
        github: None,
        commit_name: None,
        commit_email: None,
        worktree: None,
        project_key: key.map(str::to_string),
        decommissioned_at: None,
        archived_at: None,
        registered_via: None,
    }
}

/// Why: the wire shape is the contract with the daemon's method.
/// Test: this test.
#[tokio::test]
async fn ensure_call_sends_the_wire_shape_and_reads_the_index_id() {
    let seen: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::default();
    let rec = Arc::clone(&seen);
    let daemon = uds_mock::spawn(move |m, p| -> MockFuture {
        rec.lock().expect("lock").push((m.to_string(), p));
        Box::pin(async { Ok(json!({ "index_id": "demo", "created": true })) })
    })
    .await;
    let out = ensure_call(
        daemon.socket(),
        "o/demo",
        "demo",
        Path::new("/work/demo"),
        T,
    )
    .await;
    assert_eq!(
        out,
        EnsureOutcome::Ensured {
            index_id: "demo".into(),
            created: true
        }
    );
    let calls = seen.lock().expect("lock").clone();
    assert_eq!(
        calls,
        vec![(
            "search.project.ensure".to_string(),
            json!({ "project_key": "o/demo", "name": "demo", "root": "/work/demo" })
        )]
    );
}

/// Why: an overlap refusal names the index in the way; tm must surface it.
/// Test: this test.
#[tokio::test]
async fn an_overlap_refusal_names_the_overlapping_index() {
    let daemon = uds_mock::spawn(|_, _| -> MockFuture {
        Box::pin(async {
            Err(
                RpcError::new(-32009, "project_root_overlap: inside cto").with_data(
                    json!({ "error": "project_root_overlap", "overlapping_index_id": "cto" }),
                ),
            )
        })
    })
    .await;
    let out = ensure_call(daemon.socket(), "o/a", "a", Path::new("/work/cto/a"), T).await;
    assert_eq!(
        out,
        EnsureOutcome::Refused {
            code: -32009,
            message: "project_root_overlap: inside cto".into(),
            overlapping_index_id: Some("cto".into()),
        }
    );
}

/// Why: daemon down must be an outcome, not a raised error (acceptance 3).
/// Test: this test.
#[tokio::test]
async fn a_dead_socket_is_unreachable() {
    let dir = tempfile::tempdir().expect("dir");
    let out = ensure_call(
        &dir.path().join("none.sock"),
        "o/a",
        "a",
        Path::new("/w/a"),
        T,
    )
    .await;
    assert!(matches!(out, EnsureOutcome::Unreachable(_)), "{out:?}");
}

/// Why: no key or no checkout means nothing to send.
/// Test: this test.
#[test]
fn plan_is_empty_without_a_key_or_a_checkout() {
    let dir = tempfile::tempdir().expect("dir");
    let here = dir.path().to_str().expect("utf8");
    assert_eq!(
        plan(&project(here, Some("o/demo"))),
        Some(dir.path().to_path_buf())
    );
    assert_eq!(plan(&project(here, None)), None, "no key");
    assert_eq!(plan(&project(here, Some("  "))), None, "blank key");
    assert_eq!(
        plan(&project("/no/such/dir-10531", Some("o/demo"))),
        None,
        "no checkout"
    );
}

/// Why: #14185 — a daemon that found the index but queued no reindex answers a
/// result, not an error, and registration logged it as ensured. Every failed
/// outcome must reach the caller.
/// Test: this test.
#[tokio::test]
async fn a_refused_reindex_is_a_problem_the_caller_sees_14185() {
    let daemon = uds_mock::spawn(|_, _| -> MockFuture {
        Box::pin(async {
            Ok(json!({
                "index_id": "demo", "created": true, "reindex_queued": false,
                "reindex_error": { "status": 409, "body": { "error": "index_held" } },
            }))
        })
    })
    .await;
    let out = ensure_call(daemon.socket(), "o/demo", "demo", Path::new("/w/demo"), T).await;
    let root = Path::new("/w/demo");
    let told = problem(&out, root).expect("a problem");
    assert!(
        told.contains("demo") && told.contains("index_held"),
        "{told}"
    );

    let refused = EnsureOutcome::Refused {
        code: -32012,
        message: "ensure_unpark_failed".into(),
        overlapping_index_id: None,
    };
    let told = problem(&refused, root).expect("a problem");
    assert!(told.contains("ensure_unpark_failed"), "{told}");
    let down = EnsureOutcome::Unreachable("no socket".into());
    // #14528: plainly missing, with the command that builds it.
    let told = problem(&down, root).expect("a problem");
    assert!(
        told.contains("no socket")
            && told.contains("has no search index")
            && told.contains("`trusty-search index /w/demo`"),
        "{told}"
    );
    let ensured = EnsureOutcome::Ensured {
        index_id: "demo".into(),
        created: false,
    };
    assert_eq!(problem(&ensured, root), None);
}

/// Why: #14185 — registration must not wait out a slow daemon, and must not
/// read "no answer yet" as success.
/// Test: this test.
#[tokio::test]
async fn an_ensure_that_does_not_settle_is_reported_unconfirmed_14185() {
    let running = |task| RunningEnsure {
        root: PathBuf::from("/w/demo"),
        task,
    };
    let stuck = running(tokio::spawn(std::future::pending::<EnsureOutcome>()));
    let told = settled(Some(stuck), Duration::ZERO).await.expect("told");
    assert!(told.contains("has not confirmed"), "{told}");

    let done = running(tokio::spawn(async {
        EnsureOutcome::Unreachable("down".into())
    }));
    let told = settled(Some(done), T).await.expect("told");
    assert!(told.contains("down"), "{told}");
    assert_eq!(settled(None, T).await, None, "nothing was sent");
}
