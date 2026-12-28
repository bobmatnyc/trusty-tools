//! Tests for [`IndexRestore`] (#10989): a new session reopens only its
//! project's decommission park, without a reindex (#14528), and an unconfirmed
//! open is reported.
//!
//! Hermetic: trusty-search is a `uds_mock` stand-in that keeps a project map.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_common::search_rpc::METHOD_PROJECT_OPEN as METHOD_OPEN;

use super::{IndexRestore, METHOD_MAP, RestoreState, RestoreTarget};
use crate::session_manager::index_shutdown::tests::{Answer, healthy_memory, rig};
use crate::session_manager::index_shutdown::{METHOD_PARK, METHOD_RESOLVE};
use crate::uds_mock::RpcError;

/// trusty-search's "not found" code.
const NOT_FOUND: i64 = -32004;

/// The parked rows a [`stateful_search`] holds.
pub(crate) type Parked = Arc<Mutex<Vec<Value>>>;

/// The checkout `widget-idx` indexes.
const WIDGET_ROOT: &str = "/repos/acme/widget";

/// The root a parked row for `index_id` names; no two indexes share one.
fn root_of(index_id: &str) -> String {
    match index_id {
        "widget-idx" => WIDGET_ROOT.to_string(),
        other => format!("/repos/other/{other}"),
    }
}

/// A `search.project.open` answer for `widget-idx` holding `chunks`, indexed
/// two hours ago.
pub(crate) fn opened_widget(chunks: u64) -> Value {
    opened_at("widget-idx", WIDGET_ROOT, chunks)
}

fn opened_at(index_id: &str, root: &str, chunks: u64) -> Value {
    let indexed = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
    json!({
        "index_id": index_id, "root_path": root, "loaded": true, "unparked": true,
        "reindex_queued": false,
        "status": { "chunk_count": chunks, "status": "ready", "last_indexed": indexed },
    })
}

/// A parked row for `widget-idx` of `acme/widget`, with `reason`.
pub(crate) fn row(index_id: &str, key: &str, reason: &str) -> Value {
    json!({
        "index_id": index_id, "key": key, "root_path": root_of(index_id),
        "reason": reason, "parked_unix": 1,
    })
}

/// A trusty-search that keeps a map: resolve misses a parked `widget-idx`,
/// a decommission park adds its row, an open removes the row of its root.
pub(crate) fn stateful_search(parked: &Parked) -> Answer {
    let parked = Arc::clone(parked);
    Arc::new(move |method, params| {
        let mut rows = parked.lock().expect("parked");
        let is_parked = |rows: &Vec<Value>, id: &str| rows.iter().any(|r| r["index_id"] == id);
        match method {
            METHOD_RESOLVE if is_parked(&rows, "widget-idx") => {
                Err(RpcError::new(NOT_FOUND, "no live index"))
            }
            METHOD_RESOLVE => Ok(json!({ "index_id": "widget-idx" })),
            METHOD_PARK => {
                let reason = if params["decommission"] == true {
                    "decommissioned"
                } else {
                    "operator"
                };
                let id = params["index_id"].as_str().unwrap_or_default().to_string();
                rows.push(row(&id, "acme/widget", reason));
                Ok(json!({ "index_id": id, "parked": true, "unloaded": true }))
            }
            METHOD_MAP => Ok(json!({ "projects": [], "parked": *rows })),
            METHOD_OPEN => {
                let root = params["root"].as_str().unwrap_or_default().to_string();
                let Some(at) = rows.iter().position(|r| r["root_path"] == root.as_str()) else {
                    return Err(RpcError::new(NOT_FOUND, "project_not_indexed"));
                };
                let row = rows.remove(at);
                let id = row["index_id"].as_str().unwrap_or_default();
                Ok(opened_at(id, &root, 9))
            }
            other => Err(RpcError::new(-32601, format!("unexpected {other}"))),
        }
    })
}

fn target() -> RestoreTarget {
    RestoreTarget {
        identity: Some("acme/widget".into()),
        root: Some(PathBuf::from("/elsewhere/session")),
    }
}

/// Why: #10989 acceptance 4 — only a `decommissioned` park of this project is
/// undone; an operator park of the same project and another project's
/// decommission park stay parked.
/// Test: this test. Fails if `RestoreTarget::owns` drops the reason check or
/// the project match.
#[tokio::test]
async fn restore_opens_only_the_projects_decommission_park() {
    let parked: Parked = Arc::new(Mutex::new(vec![
        row("widget-idx", "acme/widget", "decommissioned"),
        row("widget-wt", "acme/widget", "operator"),
        row("gadget-idx", "acme/gadget", "decommissioned"),
    ]));
    let rig = rig(stateful_search(&parked), healthy_memory()).await;

    let state = IndexRestore::at(Some(rig.search_socket()))
        .restore(&target())
        .await;

    assert_eq!(
        state,
        RestoreState::Unparked {
            ids: vec!["widget-idx".into()]
        }
    );
    let left: Vec<Value> = parked.lock().expect("parked").clone();
    let left: Vec<&str> = left.iter().filter_map(|r| r["index_id"].as_str()).collect();
    assert_eq!(
        left,
        vec!["widget-wt", "gadget-idx"],
        "the others stay parked"
    );
    assert_eq!(
        rig.params_of(METHOD_OPEN),
        Some(json!({ "root": WIDGET_ROOT }))
    );
    // #14528: the map read and the open are the only calls.
    assert_eq!(
        rig.methods(),
        [
            format!("search:{METHOD_MAP}"),
            format!("search:{METHOD_OPEN}")
        ]
    );
}

/// Why: #10989 acceptance 4 — a project with only a non-decommission park is
/// not touched: no unpark is sent.
/// Test: this test.
#[tokio::test]
async fn an_operator_park_is_left_parked() {
    let parked: Parked = Arc::new(Mutex::new(vec![row(
        "widget-idx",
        "acme/widget",
        "operator",
    )]));
    let rig = rig(stateful_search(&parked), healthy_memory()).await;

    let state = IndexRestore::at(Some(rig.search_socket()))
        .restore(&target())
        .await;

    assert_eq!(state, RestoreState::NothingParked);
    assert_eq!(parked.lock().expect("parked").len(), 1, "still parked");
    assert!(
        !rig.methods().contains(&format!("search:{METHOD_OPEN}")),
        "{:?}",
        rig.methods()
    );
}

/// Why: a project with no identity matches a row by the checkout it contains.
/// Test: this test. Fails if the root arm of `RestoreTarget::owns` is removed.
#[tokio::test]
async fn a_project_without_identity_matches_by_root() {
    let parked: Parked = Arc::new(Mutex::new(vec![row(
        "widget-idx",
        "root:/repos/acme/widget",
        "decommissioned",
    )]));
    let rig = rig(stateful_search(&parked), healthy_memory()).await;
    let target = RestoreTarget {
        identity: None,
        root: Some(PathBuf::from("/repos/acme/widget/.claude/worktrees/s1")),
    };

    let state = IndexRestore::at(Some(rig.search_socket()))
        .restore(&target)
        .await;

    assert_eq!(
        state,
        RestoreState::Unparked {
            ids: vec!["widget-idx".into()]
        }
    );
}

/// Why: Fail-Open Check (#10989) — an open the daemon refuses, answers for
/// another index, or does not know is a failure naming the index; so is a map
/// that cannot be read. #14528: an older daemon gets no unpark, as that queues a
/// reindex.
/// Test: this test, one row per arm. Treating any arm as success fails it.
#[tokio::test]
async fn an_unconfirmed_open_is_a_failure_naming_the_index() {
    let decommissioned =
        || json!({ "parked": [row("widget-idx", "acme/widget", "decommissioned")] });
    let arms: Vec<(&str, Answer, Vec<String>)> = vec![
        (
            "open refused",
            Arc::new(move |m: &str, _: &Value| match m {
                METHOD_MAP => Ok(decommissioned()),
                _ => Err(RpcError::new(-32603, "project map unwritable")),
            }),
            vec!["widget-idx".into()],
        ),
        (
            "another index answered",
            Arc::new(move |m: &str, _: &Value| match m {
                METHOD_MAP => Ok(decommissioned()),
                _ => Ok(opened_at("other-idx", WIDGET_ROOT, 9)),
            }),
            vec!["widget-idx".into()],
        ),
        (
            "older daemon",
            Arc::new(move |m: &str, _: &Value| match m {
                METHOD_MAP => Ok(decommissioned()),
                "search.indexes.list" => Ok(json!({ "indexes": [] })),
                METHOD_OPEN => Err(RpcError::new(-32601, "method not found")),
                other => panic!("an older daemon was asked {other}"),
            }),
            vec!["widget-idx".into()],
        ),
        (
            "map unreadable",
            Arc::new(|_: &str, _: &Value| Err(RpcError::new(-32603, "map corrupt"))),
            vec![],
        ),
    ];
    for (name, search, want_ids) in arms {
        let rig = rig(search, healthy_memory()).await;
        let state = IndexRestore::at(Some(rig.search_socket()))
            .restore(&target())
            .await;
        match state {
            RestoreState::Failed { ids, error } => {
                assert_eq!(ids, want_ids, "{name}: {error}");
                assert!(!error.is_empty(), "{name}");
            }
            other => panic!("{name}: expected Failed, got {other:?}"),
        }
    }
}

/// Why: no trusty-search daemon means nothing can be parked-and-loaded; it is
/// reported, never a failure and never "unparked".
/// Test: this test.
#[tokio::test]
async fn no_daemon_is_not_running() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = IndexRestore::at(Some(dir.path().join("absent.sock")))
        .restore(&target())
        .await;
    assert_eq!(state, RestoreState::NotRunning);
}

/// Why: #14185 — an opened index that is empty or stale must not read as
/// restored, and must not fail the start; a failure beside it still fails.
/// Test: this test.
#[tokio::test]
async fn an_opened_index_that_is_not_ready_is_a_warning_14185() {
    for (arm, answer) in open_arms() {
        let rig = rig(answer, healthy_memory()).await;
        let state = IndexRestore::at(Some(rig.search_socket()))
            .restore(&target())
            .await;
        match (arm, &state) {
            ("ready", RestoreState::Unparked { ids }) => assert_eq!(ids, &["widget-idx"]),
            ("empty", RestoreState::NotRefreshed { ids, warning }) => {
                assert_eq!(ids, &["widget-idx"]);
                assert!(warning.contains("is empty"), "{warning}");
            }
            ("loading", RestoreState::Failed { ids, error }) => {
                assert_eq!(ids, &["widget-idx"]);
                assert!(error.contains("index_loading"), "{error}");
            }
            (_, other) => panic!("{arm}: unexpected {other:?}"),
        }
        assert_eq!(state.warning().is_some(), arm != "ready", "{arm}");
    }
}

/// A trusty-search holding `widget-idx`'s decommission park, which answers an
/// open with `reply`. An open of any other root, such as a session's own
/// checkout, is ready (#14528).
pub(crate) fn open_answering(reply: Result<Value, RpcError>) -> Answer {
    Arc::new(move |m: &str, params: &Value| match m {
        METHOD_MAP => Ok(json!({ "parked": [row("widget-idx", "acme/widget", "decommissioned")] })),
        METHOD_OPEN if params["root"] != WIDGET_ROOT => {
            let root = params["root"].as_str().unwrap_or_default();
            Ok(opened_at("own-idx", root, 9))
        }
        _ => reply.clone(),
    })
}

/// A daemon that has the index but still loads it.
pub(crate) fn open_still_loading() -> Answer {
    let data = json!({ "error": "index_loading", "index_id": "widget-idx" });
    open_answering(Err(RpcError::new(-32002, "index_loading").with_data(data)))
}

/// A trusty-search that cannot read its project map (#14185).
pub(crate) fn unreadable_map() -> Answer {
    Arc::new(|_: &str, _: &Value| Err(RpcError::new(-32603, "map corrupt")))
}

/// The open answers a session start goes on with (#14185, #14528); all but
/// `ready` warn.
pub(crate) fn open_arms() -> Vec<(&'static str, Answer)> {
    vec![
        ("ready", open_answering(Ok(opened_widget(9)))),
        ("empty", open_answering(Ok(opened_widget(0)))),
        ("loading", open_still_loading()),
    ]
}
