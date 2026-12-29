//! Tests for a session name that several records share (#14104).
//!
//! Why: a decommissioned record keeps its name, so `tm sessions stop <name>`
//! resolved to the tombstone listed first and failed while the live session
//! kept running. Every id-or-name verb uses the same resolver, so each verb
//! group is pinned here.
//! What: a stub daemon lists the shared-name records and logs every request;
//! each test drives the `session` dispatcher and reads the log.
//! Test: this file IS the test module.

use std::future::IntoFuture as _;
use std::sync::{Arc, Mutex};

use axum::http::{Method, StatusCode, Uri};

use crate::cli::SessionAction;
use crate::commands::session::session;

/// The shared name and the two id prefixes are the issue's own example.
const NAME: &str = "tm-install-check";
const TOMBSTONE: &str = "415ca39b-0000-4000-8000-000000000001";
const TOMBSTONE_2: &str = "415ca39b-0000-4000-8000-000000000002";
const STOPPED: &str = "77777777-0000-4000-8000-000000000001";
const LIVE: &str = "3eca6d59-0000-4000-8000-000000000001";
const LIVE_2: &str = "3eca6d59-0000-4000-8000-000000000002";

const DECOMMISSIONED: (&str, &str) = (TOMBSTONE, "decommissioned");

/// Every request the stub served, as `"<METHOD> <path>"`.
type Hits = Arc<Mutex<Vec<String>>>;

/// Serve managed records `(id, state)` that all hold [`NAME`]. `project` lists
/// a live project session of that name too.
async fn daemon_with(
    managed: &[(&str, &str)],
    project: bool,
) -> (trusty_mpm::client::DaemonClient, Hits) {
    let rows: Vec<_> = managed
        .iter()
        .map(|(id, state)| {
            serde_json::json!({
                "id": id, "name": NAME, "state": state, "persisted_state": state
            })
        })
        .collect();
    let managed_list = serde_json::json!({ "sessions": rows }).to_string();
    let project_rows = if project {
        vec![serde_json::json!({
            "id": "22222222-0000-4000-8000-000000000001", "workdir": "/work",
            "status": "Active", "tmux_name": NAME
        })]
    } else {
        Vec::new()
    };
    let project_list = serde_json::json!({ "sessions": project_rows }).to_string();
    // One body that satisfies the send, activity, output, pause and rename replies.
    let reply = serde_json::json!({
        "id": LIVE, "name": NAME, "sent": true, "tmux_name": NAME, "output": "ran",
        "raw_pane": "", "runtime_active": true, "state": "idle", "summary": "idle",
        "confidence": 1.0, "cache_hit": false, "input_tokens": 0, "output_tokens": 0,
        "latency_ms": 0, "total_input_tokens": 0, "total_output_tokens": 0
    })
    .to_string();
    let hits: Hits = Arc::default();
    let log = hits.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
        let path = uri.path().to_string();
        log.lock().unwrap().push(format!("{method} {path}"));
        let answer = match (method.as_str(), path.as_str()) {
            ("GET", "/api/v1/sessions/managed") => (StatusCode::OK, managed_list.clone()),
            ("GET", "/sessions") => (StatusCode::OK, project_list.clone()),
            // `resume` reads the record first; a 404 ends it before any tmux call.
            ("GET", p) if p.starts_with("/api/v1/") && p.ends_with("01") => {
                (StatusCode::NOT_FOUND, "no such session".to_string())
            }
            (_, p) if p.starts_with("/sessions/") && !project => {
                (StatusCode::NOT_FOUND, "no such session".to_string())
            }
            _ => (StatusCode::OK, reply.clone()),
        };
        std::future::ready(answer)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app).into_future());
    let client = trusty_mpm::client::DaemonClient::with_client(
        reqwest::Client::new(),
        format!("http://{addr}"),
    );
    (client, hits)
}

/// Requests other than the two list reads.
fn acted(hits: &Hits) -> Vec<String> {
    hits.lock()
        .unwrap()
        .iter()
        .filter(|h| *h != "GET /api/v1/sessions/managed" && *h != "GET /sessions")
        .cloned()
        .collect()
}

/// Requests that name a managed session by id.
fn managed_acted(hits: &Hits) -> Vec<String> {
    let mut all = acted(hits);
    all.retain(|h| h.contains("/api/v1/sessions/managed/"));
    all
}

fn stop(target: &str) -> SessionAction {
    SessionAction::Stop {
        id_or_name: target.to_string(),
    }
}

fn resume(target: &str) -> SessionAction {
    SessionAction::Resume {
        id_or_name: Some(target.to_string()),
        all: false,
        dry_run: false,
    }
}

fn pause(target: &str) -> SessionAction {
    SessionAction::Pause {
        id_or_name: target.to_string(),
        note: None,
    }
}

/// One action of every verb group that takes an id or a name.
fn every_verb(target: &str) -> Vec<SessionAction> {
    let id = || target.to_string();
    vec![
        stop(target),
        resume(target),
        SessionAction::Restart { id_or_name: id() },
        SessionAction::Rename {
            arg1: id(),
            arg2: Some("tm-new".to_string()),
        },
        SessionAction::Send {
            id: id(),
            text: "hi".to_string(),
        },
        SessionAction::Activity { id: id() },
        SessionAction::Info { id_or_name: id() },
        SessionAction::Output {
            id_or_name: id(),
            lines: 5,
            summarize: false,
        },
        pause(target),
        SessionAction::Run {
            id_or_name: id(),
            command: "ls".to_string(),
            summarize: false,
        },
        SessionAction::Events { id_or_name: id() },
    ]
}

async fn error_of(daemon: &trusty_mpm::client::DaemonClient, action: SessionAction) -> String {
    let label = format!("{action:?}");
    match session(daemon, action).await {
        Ok(()) => panic!("expected an error, {label} succeeded"),
        Err(e) => format!("{e:#}"),
    }
}

/// The issue's example: the tombstone is listed first, the live one is stopped.
#[tokio::test]
async fn stop_by_shared_name_stops_the_live_session_14104() {
    let records = [DECOMMISSIONED, (STOPPED, "stopped"), (LIVE, "active")];
    let (daemon, hits) = daemon_with(&records, false).await;
    let result = session(&daemon, stop(NAME)).await;
    assert_eq!(
        acted(&hits),
        vec![format!("POST /api/v1/sessions/managed/{LIVE}/runtime-stop")]
    );
    result.expect("the live session must stop");
}

/// The one non-terminal record is a stopped one: `stop` still reaches it.
#[tokio::test]
async fn stop_by_shared_name_reaches_the_one_stopped_record_14104() {
    let (daemon, hits) = daemon_with(&[DECOMMISSIONED, (STOPPED, "stopped")], false).await;
    session(&daemon, stop(NAME)).await.expect("stop");
    assert_eq!(
        acted(&hits),
        vec![format!(
            "POST /api/v1/sessions/managed/{STOPPED}/runtime-stop"
        )]
    );
}

/// Only tombstones hold the name: a clear error, and no managed request.
#[tokio::test]
async fn stop_with_only_tombstones_says_no_live_session_14104() {
    let records = [DECOMMISSIONED, (TOMBSTONE_2, "deleted")];
    let (daemon, hits) = daemon_with(&records, false).await;
    let err = error_of(&daemon, stop(NAME)).await;
    assert!(
        err.contains(NAME) && err.contains("no live session"),
        "{err}"
    );
    assert!(managed_acted(&hits).is_empty(), "{:?}", acted(&hits));
}

/// A live project session wins over a managed tombstone of the same name.
#[tokio::test]
async fn stop_and_pause_reach_the_live_project_session_past_a_tombstone_14104() {
    for (action, want) in [
        (stop(NAME), format!("DELETE /sessions/{NAME}")),
        (pause(NAME), format!("POST /sessions/{NAME}/pause")),
    ] {
        let (daemon, hits) = daemon_with(&[DECOMMISSIONED], true).await;
        session(&daemon, action).await.expect("project session");
        assert_eq!(acted(&hits), vec![want]);
    }
}

/// An exact id reaches its own record, a tombstone included, as before.
#[tokio::test]
async fn stop_by_exact_id_still_reaches_a_record_that_is_not_live_14104() {
    for id in [TOMBSTONE, STOPPED, LIVE] {
        let records = [(LIVE, "active"), (STOPPED, "stopped"), DECOMMISSIONED];
        let (daemon, hits) = daemon_with(&records, false).await;
        session(&daemon, stop(id)).await.expect("stop by id");
        assert_eq!(
            acted(&hits),
            vec![format!("POST /api/v1/sessions/managed/{id}/runtime-stop")]
        );
    }
}

/// Two live sessions share the name: every verb refuses, lists both full ids
/// and leaves out the tombstone, and sends nothing beyond the list reads.
#[tokio::test]
async fn every_verb_refuses_two_live_sessions_of_one_name_14104() {
    for action in every_verb(NAME) {
        let label = format!("{action:?}");
        let records = [DECOMMISSIONED, (LIVE, "active"), (LIVE_2, "active")];
        let (daemon, hits) = daemon_with(&records, false).await;
        let err = error_of(&daemon, action).await;
        assert!(err.contains(LIVE) && err.contains(LIVE_2), "{label}: {err}");
        assert!(!err.contains(TOMBSTONE), "{label}: {err}");
        assert!(acted(&hits).is_empty(), "{label}: {:?}", acted(&hits));
    }
}

/// `resume` and `restart` act on the live record. The stub's 404 on the record
/// read ends both, so only the requested ids are asserted.
#[tokio::test]
async fn resume_and_restart_by_shared_name_reach_the_live_session_14104() {
    let read = format!("GET /api/v1/sessions/managed/{LIVE}");
    let stopped = format!("POST /api/v1/sessions/managed/{LIVE}/runtime-stop");
    let restart = SessionAction::Restart {
        id_or_name: NAME.to_string(),
    };
    for (action, want) in [
        (resume(NAME), vec![read.clone()]),
        (restart, vec![stopped, read]),
    ] {
        let (daemon, hits) = daemon_with(&[DECOMMISSIONED, (LIVE, "active")], false).await;
        let _ = error_of(&daemon, action).await;
        assert_eq!(acted(&hits), want);
    }
}

/// `rename` and `send` act on the live record.
#[tokio::test]
async fn rename_and_send_by_shared_name_reach_the_live_session_14104() {
    let rename = SessionAction::Rename {
        arg1: NAME.to_string(),
        arg2: Some("tm-new".to_string()),
    };
    let send = SessionAction::Send {
        id: NAME.to_string(),
        text: "hi".to_string(),
    };
    for (action, prefix) in [
        (rename, format!("PATCH /api/v1/sessions/managed/{LIVE}")),
        (send, format!("POST /api/v1/sessions/managed/{LIVE}/")),
    ] {
        let (daemon, hits) = daemon_with(&[DECOMMISSIONED, (LIVE, "active")], false).await;
        session(&daemon, action).await.expect("live session");
        let acted = acted(&hits);
        assert!(
            acted.len() == 1 && acted[0].starts_with(&prefix),
            "{acted:?}"
        );
    }
}

/// The status verbs read the live record.
#[tokio::test]
async fn activity_output_and_info_by_shared_name_read_the_live_session_14104() {
    let activity = SessionAction::Activity {
        id: NAME.to_string(),
    };
    let output = SessionAction::Output {
        id_or_name: NAME.to_string(),
        lines: 5,
        summarize: false,
    };
    for (action, route) in [(activity, "activity"), (output, "output")] {
        let (daemon, hits) = daemon_with(&[DECOMMISSIONED, (LIVE, "active")], false).await;
        session(&daemon, action).await.expect("live session");
        assert_eq!(
            acted(&hits),
            vec![format!("GET /api/v1/sessions/managed/{LIVE}/{route}")]
        );
    }
    let (daemon, _hits) = daemon_with(&[DECOMMISSIONED, (LIVE, "active")], false).await;
    let found = super::target::info(&daemon, NAME).await.expect("info");
    assert_eq!(found["id"], LIVE, "{found}");
}

/// `pause` refuses a managed session and names the live id as the alternative.
#[tokio::test]
async fn pause_by_shared_name_names_the_live_session_14104() {
    let (daemon, hits) = daemon_with(&[DECOMMISSIONED, (LIVE, "active")], false).await;
    let err = error_of(&daemon, pause(NAME)).await;
    assert!(err.contains(&format!("tm sessions stop {LIVE}")), "{err}");
    assert!(acted(&hits).is_empty(), "{:?}", acted(&hits));
}

/// Answer the managed list with `managed`, `DELETE /sessions/*` with `delete`,
/// and log every request.
async fn daemon_answering(
    managed: (StatusCode, &'static str),
    delete: (StatusCode, &'static str),
) -> (trusty_mpm::client::DaemonClient, Hits) {
    let hits: Hits = Arc::default();
    let log = hits.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
        log.lock().unwrap().push(format!("{method} {}", uri.path()));
        let answer = match method {
            Method::DELETE => delete,
            _ => managed,
        };
        std::future::ready(answer)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app).into_future());
    let client = trusty_mpm::client::DaemonClient::with_client(
        reqwest::Client::new(),
        format!("http://{addr}"),
    );
    (client, hits)
}

/// An unread managed list is no proof that the name is not managed: the project
/// DELETE would decommission a live managed record and print "stopped".
#[tokio::test]
async fn stop_refuses_when_the_managed_list_cannot_be_read_14104() {
    for managed in [
        (StatusCode::INTERNAL_SERVER_ERROR, "store error"),
        (StatusCode::OK, "not json"),
    ] {
        let (daemon, hits) = daemon_answering(managed, (StatusCode::OK, "{}")).await;
        let err = error_of(&daemon, stop(NAME)).await;
        assert!(err.contains("could not list managed sessions"), "{err}");
        assert!(acted(&hits).is_empty(), "{:?}", acted(&hits));
    }
}

/// The daemon's refusal of a shared project name reaches the operator with the
/// ids; a name the daemon does not know keeps its own error.
#[tokio::test]
async fn stop_shows_the_daemons_refusal_of_a_shared_project_name_14104() {
    let list = (StatusCode::OK, r#"{"sessions": []}"#);
    let refusal = r#"{"error": "unprocessable: ambiguous (id-1, id-2)"}"#;
    let (daemon, _) = daemon_answering(list, (StatusCode::UNPROCESSABLE_ENTITY, refusal)).await;
    let err = error_of(&daemon, stop(NAME)).await;
    assert!(err.contains("ambiguous (id-1, id-2)"), "{err}");
    let (daemon, _) = daemon_answering(list, (StatusCode::NOT_FOUND, "{}")).await;
    let err = error_of(&daemon, stop(NAME)).await;
    assert!(err.contains("no live session"), "{err}");
}
