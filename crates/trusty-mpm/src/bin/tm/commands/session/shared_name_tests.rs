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

/// The live project session.
const PROJECT: &str = "22222222-0000-4000-8000-000000000001";

const DECOMMISSIONED: (&str, &str) = (TOMBSTONE, "decommissioned");

/// Every request the stub served, as `"<METHOD> <path>"`.
type Hits = Arc<Mutex<Vec<String>>>;

/// Serve managed records `(id, state)` that all hold [`NAME`]. `project` lists
/// a live project session of that name too.
async fn daemon_with(
    managed: &[(&str, &str)],
    project: bool,
) -> (trusty_mpm::client::DaemonClient, Hits) {
    let managed: Vec<_> = managed.iter().map(|(id, s)| (*id, NAME, *s)).collect();
    let project: &[_] = if project { &[(PROJECT, NAME)] } else { &[] };
    daemon_listing(&managed, project).await
}

/// Serve managed records `(id, name, state)` and live project sessions
/// `(id, name)`; without a project session its routes answer 404.
async fn daemon_listing(
    managed: &[(&str, &str, &str)],
    project: &[(&str, &str)],
) -> (trusty_mpm::client::DaemonClient, Hits) {
    let rows: Vec<_> = managed
        .iter()
        .map(|(id, name, state)| {
            serde_json::json!({
                "id": id, "name": name, "state": state, "persisted_state": state
            })
        })
        .collect();
    let project_rows: Vec<_> = project
        .iter()
        .map(|(id, name)| {
            serde_json::json!({
                "id": id, "workdir": "/work", "status": "Active", "tmux_name": name
            })
        })
        .collect();
    daemon_rows(&rows, &project_rows).await
}

/// Serve these managed and project rows as the daemon's two lists.
async fn daemon_rows(
    managed: &[serde_json::Value],
    project: &[serde_json::Value],
) -> (trusty_mpm::client::DaemonClient, Hits) {
    let no_project = project.is_empty();
    let managed_list = serde_json::json!({ "sessions": managed }).to_string();
    let project_list = serde_json::json!({ "sessions": project }).to_string();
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
            (_, p) if p.starts_with("/sessions/") && no_project => {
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

/// Answer the lists with `managed`, every `/sessions/*` route with `refusal`,
/// and log every request.
async fn daemon_answering(
    managed: (StatusCode, &'static str),
    refusal: (StatusCode, &'static str),
) -> (trusty_mpm::client::DaemonClient, Hits) {
    let hits: Hits = Arc::default();
    let log = hits.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
        log.lock().unwrap().push(format!("{method} {}", uri.path()));
        let answer = if uri.path().starts_with("/sessions/") {
            refusal
        } else {
            managed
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

/// The verbs that skip tombstones, other than `stop`.
fn other_live_verbs(target: &str) -> Vec<SessionAction> {
    let mut verbs = every_verb(target);
    verbs.retain(|v| {
        !matches!(
            v,
            SessionAction::Stop { .. }
                | SessionAction::Send { .. }
                | SessionAction::Activity { .. }
                | SessionAction::Info { .. }
                | SessionAction::Output { .. }
        )
    });
    verbs
}

/// Drive `action` on the name `tm-api` that only a tombstone holds, while
/// `tm-api-2` is live in either store: a refusal, and no request.
async fn assert_no_prefix_match(action: impl Fn() -> SessionAction) {
    let dead = (TOMBSTONE, "tm-api", "decommissioned");
    let managed = [dead, (LIVE, "tm-api-2", "active")];
    let project = [(PROJECT, "tm-api-2")];
    for (managed, project) in [(&managed[..], &project[..0]), (&managed[..1], &project[..])] {
        let label = format!("{:?}", action());
        let (daemon, hits) = daemon_listing(managed, project).await;
        let err = error_of(&daemon, action()).await;
        assert!(err.contains("no live session"), "{label}: {err}");
        assert!(!err.contains(LIVE), "{label}: {err}");
        assert!(acted(&hits).is_empty(), "{label}: {:?}", acted(&hits));
    }
}

/// `stop tm-api` never stops `tm-api-2` because `tm-api` is a tombstone.
#[tokio::test]
async fn stop_of_a_tombstones_name_takes_no_prefix_match_14104() {
    assert_no_prefix_match(|| stop("tm-api")).await;
}

/// The same for every other verb that skips tombstones.
#[tokio::test]
async fn other_verbs_on_a_tombstones_name_take_no_prefix_match_14104() {
    let count = other_live_verbs("tm-api").len();
    assert_eq!(count, 6, "resume, restart, rename, pause, run, events");
    for i in 0..count {
        assert_no_prefix_match(|| other_live_verbs("tm-api").remove(i)).await;
    }
}

/// The live project session with exactly the name is the target, not the
/// managed one that only shares the prefix.
#[tokio::test]
async fn an_exact_project_name_beats_a_managed_prefix_match_14104() {
    let managed = [
        (TOMBSTONE, "tm-api", "decommissioned"),
        (LIVE, "tm-api-2", "active"),
    ];
    let deleted = "DELETE /sessions/tm-api";
    for (action, managed, want) in [
        (stop("tm-api"), &managed[..], deleted),
        (stop("tm-api"), &managed[1..], deleted),
        (
            resume("tm-api"),
            &managed[..],
            "POST /sessions/tm-api/resume",
        ),
    ] {
        let (daemon, hits) = daemon_listing(managed, &[(PROJECT, "tm-api")]).await;
        let result = session(&daemon, action).await;
        assert_eq!(acted(&hits), vec![want]);
        result.expect("project session");
    }
}

/// Stopped managed records and a live project session share the name: `stop`
/// names them all and sends nothing, instead of reporting success.
#[tokio::test]
async fn stop_names_a_stopped_record_and_the_live_project_session_14104() {
    let stopped = [(STOPPED, "stopped"), (TOMBSTONE_2, "stopped")];
    for managed in [&stopped[..1], &stopped[..]] {
        let (daemon, hits) = daemon_with(managed, true).await;
        let err = error_of(&daemon, stop(NAME)).await;
        for (id, _) in managed {
            assert!(err.contains(id), "{err}");
        }
        assert!(err.contains(&format!("use its id {PROJECT}")), "{err}");
        assert!(acted(&hits).is_empty(), "{:?}", acted(&hits));
    }
}

/// A managed row of [`NAME`] with the displayed and the stored `state`, on the
/// tmux server `socket` (`Null` is the default server).
fn managed_on(id: &str, state: (&str, &str), socket: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": NAME, "state": state.0, "persisted_state": state.1,
        "tmux_socket": socket
    })
}

/// The live-looking project row of [`NAME`]; the daemon leaves the socket out
/// for the default server.
fn project_on(socket: Option<&str>) -> serde_json::Value {
    let mut row = serde_json::json!({
        "id": PROJECT, "workdir": "", "status": "Active", "tmux_name": NAME
    });
    if let Some(socket) = socket {
        row["tmux_socket"] = socket.into();
    }
    row
}

/// The daemon registers the pane of a managed session as a project row too.
/// After claude exits, the managed record is stopped, and that row still reads
/// Active. On one tmux server the two are one session: `stop` asks the managed
/// record to end its pane, and nothing else, as before #14104.
#[tokio::test]
async fn stop_of_a_stopped_record_goes_past_its_twin_on_one_server_14104() {
    for state in [
        ("stopped", "stopped"),
        ("stopped", "active"),
        ("errored", "errored"),
    ] {
        for socket in [None, Some("/tmp/tmux-1/tm-ws-a")] {
            let managed = managed_on(STOPPED, state, socket.into());
            let (daemon, hits) = daemon_rows(&[managed], &[project_on(socket)]).await;
            let result = session(&daemon, stop(NAME)).await;
            assert_eq!(
                acted(&hits),
                vec![format!(
                    "POST /api/v1/sessions/managed/{STOPPED}/runtime-stop"
                )],
                "{state:?} {socket:?}: {result:?}"
            );
            result.expect("the managed stop");
        }
    }
}

/// On different tmux servers the two are different sessions, and an older
/// daemon does not name the managed one's server: a refusal with both ids.
#[tokio::test]
async fn stop_refuses_a_live_project_session_on_another_or_unknown_server_14104() {
    let (a, b) = ("/tmp/tmux-1/tm-ws-a", "/tmp/tmux-1/tm-ws-b");
    let stopped = ("stopped", "stopped");
    let mut unknown = managed_on(STOPPED, stopped, ().into());
    unknown.as_object_mut().expect("row").remove("tmux_socket");
    for (managed, project, why) in [
        (managed_on(STOPPED, stopped, a.into()), None, "different"),
        (
            managed_on(STOPPED, stopped, ().into()),
            Some(a),
            "different",
        ),
        (managed_on(STOPPED, stopped, a.into()), Some(b), "different"),
        (unknown, None, "does not say"),
    ] {
        let (daemon, hits) = daemon_rows(&[managed], &[project_on(project)]).await;
        let err = error_of(&daemon, stop(NAME)).await;
        assert!(err.contains(STOPPED) && err.contains(PROJECT), "{err}");
        assert!(err.contains(why), "{err}");
        assert!(acted(&hits).is_empty(), "{:?}", acted(&hits));
    }
}

/// A project delete may decommission a managed record of the name that is not
/// stored as stopped (#14627), so the project id is advised only when all are.
#[tokio::test]
async fn stop_advises_an_id_only_when_no_record_can_be_lost_14104() {
    let row = |id, state| managed_on(id, state, "/tmp/tmux-1/tm-ws-a".into());
    let stopped = row(STOPPED, ("stopped", "stopped"));
    let mut unsaid = row(STOPPED, ("stopped", "stopped"));
    unsaid
        .as_object_mut()
        .expect("row")
        .remove("persisted_state");
    for (managed, advised) in [
        (vec![stopped.clone()], true),
        (vec![row(STOPPED, ("errored", "errored"))], false),
        (vec![row(STOPPED, ("stopped", "active"))], false),
        (vec![unsaid], false),
        (vec![stopped, row(LIVE_2, ("errored", "errored"))], false),
    ] {
        let (daemon, hits) = daemon_rows(&managed, &[project_on(None)]).await;
        let err = error_of(&daemon, stop(NAME)).await;
        assert!(err.contains(STOPPED) && err.contains(PROJECT), "{err}");
        assert_eq!(err.contains("use its id"), advised, "{managed:?}: {err}");
        assert!(acted(&hits).is_empty(), "{:?}", acted(&hits));
    }
}

/// The daemon's refusal of a shared project name keeps its ids on every verb
/// that takes the project route.
#[tokio::test]
async fn project_verbs_show_the_ids_of_the_daemons_refusal_14104() {
    let list = (StatusCode::OK, r#"{"sessions": []}"#);
    let refusal = r#"{"error": "unprocessable: ambiguous (id-1, id-2)"}"#;
    let mut verbs = every_verb(NAME);
    verbs.retain(|v| {
        matches!(
            v,
            SessionAction::Pause { .. }
                | SessionAction::Resume { .. }
                | SessionAction::Run { .. }
                | SessionAction::Output { .. }
        )
    });
    assert_eq!(verbs.len(), 4);
    for action in verbs {
        let label = format!("{action:?}");
        let (daemon, _) = daemon_answering(list, (StatusCode::UNPROCESSABLE_ENTITY, refusal)).await;
        let err = error_of(&daemon, action).await;
        assert!(err.contains("ambiguous (id-1, id-2)"), "{label}: {err}");
    }
}
