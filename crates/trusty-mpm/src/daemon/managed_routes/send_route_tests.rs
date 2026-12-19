//! Tests for `POST /api/v1/sessions/managed/{id}/send` (#11796).
//!
//! Why: the REST route behind `tm sessions send` typed into a Claude Code
//! input box that already held a draft, pressed Enter, and answered
//! `sent: true`, submitting the draft and the message as one turn. MCP
//! `session_send` already refused that (#10747); the route must too.
//! What: drives [`super::cores::send_core`] (the body both HTTP and the
//! socket serve) over a [`FakeTmuxDriver`] whose input box holds a draft, and
//! over one whose box is empty.
//! Test: this file IS the test module.

use std::path::PathBuf;
use std::sync::Arc;

use super::SendInputRequest;
use super::cores::send_core;
use crate::daemon::rpc::managed::outcome::{RouteBody, RouteOutcome};
use crate::daemon::state::DaemonState;
use crate::session_manager::ManagedSessionState;
use crate::session_manager::tests::FakeTmuxDriver;

/// The #11796 incident: the owner's unsent draft sits in the `❯` box.
const DRAFT_BOX: &str = "out\n────────────\n❯ draft do not send\n────────────\n";

/// A Claude Code input box with nothing typed.
const EMPTY_BOX: &str = "out\n────────────\n❯ \n────────────\n";

/// An Active Claude Code session on pane `%1`; `escaped` is the box the
/// pre-type read sees, `plain` every other capture.
async fn active_session(
    root: &tempfile::TempDir,
    escaped: &str,
    plain: &str,
) -> (Arc<DaemonState>, Arc<FakeTmuxDriver>, String) {
    let fake = FakeTmuxDriver::new();
    *fake.pane_id_override.lock().unwrap() = Some("%1".into());
    fake.escaped_capture_responses
        .lock()
        .unwrap()
        .insert("%1".into(), escaped.into());
    fake.capture_responses
        .lock()
        .unwrap()
        .insert("%1".into(), plain.into());
    let state = Arc::new(
        DaemonState::with_root_isolated_managed_and_driver(root.path().to_path_buf(), fake.clone())
            .await,
    );
    let mgr = state.session_manager().await;
    let record = mgr
        .create(
            "task".into(),
            Some(PathBuf::from("/tmp/x")),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    {
        let mut store = mgr.store.write().await;
        let mut r = store.get(&record.id).await.expect("record");
        r.state = ManagedSessionState::Active;
        store.upsert(r).await.expect("mark active");
    }
    (state, fake, record.id.to_string())
}

/// The JSON body of a route outcome.
fn json_body(outcome: &RouteOutcome) -> serde_json::Value {
    match &outcome.body {
        RouteBody::Json(v) => v.clone(),
        RouteBody::Text(s) => panic!("expected a JSON body, got text: {s}"),
    }
}

/// #11796: a draft in the box refuses the send. Nothing is typed, no key is
/// pressed (no C-u), and the answer is a 409 with `sent: false` and the
/// reason. Pre-fix the route pressed Enter on the draft and answered 200.
/// Test: this function IS the test.
#[tokio::test]
async fn rest_send_refuses_a_typed_draft() {
    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, fake, id) = active_session(&root, DRAFT_BOX, DRAFT_BOX).await;

    // #13308: a ledger token, so the refuse default leaves the box check to decide.
    let outcome = send_core(
        &state,
        &id,
        SendInputRequest {
            text: "Task: zz-T00@0101 hello control".into(),
            origin: None,
        },
    )
    .await;

    let body = json_body(&outcome);
    assert_eq!(outcome.status, 409, "{body}");
    assert_eq!(body["sent"], serde_json::json!(false), "{body}");
    assert_eq!(body["submit_state"], "input_not_empty", "{body}");
    assert!(body["reason"].is_string(), "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("input_not_empty")),
        "the client prints `error`: {body}"
    );
    assert!(fake.pane_literal_calls.lock().unwrap().is_empty(), "typed");
    assert!(
        fake.pane_key_calls.lock().unwrap().is_empty(),
        "key pressed"
    );
    assert!(
        fake.pane_send_calls.lock().unwrap().is_empty(),
        "text+Enter"
    );
}

/// #11796: an empty box still delivers: 200, `sent: true`, `submitted`.
/// Paired with `rest_send_refuses_a_typed_draft`, this proves the verdict
/// tracks the box rather than refusing every send.
/// Test: this function IS the test.
#[tokio::test]
async fn rest_send_delivers_into_an_empty_box() {
    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, fake, id) = active_session(
        &root,
        EMPTY_BOX,
        "● Working…\n❯ Task: zz-T00@0101 hello control\n",
    )
    .await;

    // #13308: a ledger token, so the refuse default leaves the box check to decide.
    let outcome = send_core(
        &state,
        &id,
        SendInputRequest {
            text: "Task: zz-T00@0101 hello control".into(),
            origin: None,
        },
    )
    .await;

    let body = json_body(&outcome);
    assert_eq!(outcome.status, 200, "{body}");
    assert_eq!(body["sent"], serde_json::json!(true), "{body}");
    assert_eq!(body["submit_state"], "submitted", "{body}");
    assert!(body.get("error").is_none(), "{body}");
    let keys = fake.pane_key_calls.lock().unwrap().clone();
    assert_eq!(keys, vec![("%1".to_string(), "Enter".to_string())]);
}

/// #12897: write `[pm] task_ref_mode = "refuse"` under the daemon's root.
fn set_refuse(root: &tempfile::TempDir) {
    std::fs::write(
        root.path().join("config.toml"),
        "[pm]\ntask_ref_mode = \"refuse\"\n",
    )
    .expect("write config");
}

/// #13308: write the explicit `[pm] task_ref_mode = "warn"` opt-out.
fn set_warn(root: &tempfile::TempDir) {
    std::fs::write(
        root.path().join("config.toml"),
        "[pm]\ntask_ref_mode = \"warn\"\n",
    )
    .expect("write config");
}

/// The tmux calls the fake recorded against a pane or session.
fn tmux_calls(fake: &FakeTmuxDriver) -> usize {
    fake.pane_literal_calls.lock().unwrap().len()
        + fake.pane_key_calls.lock().unwrap().len()
        + fake.pane_send_calls.lock().unwrap().len()
        + fake.pane_capture_calls.lock().unwrap().len()
        + fake.send_calls.lock().unwrap().len()
}

/// A send request with the default (relay) origin.
fn relay(text: &str) -> SendInputRequest {
    SendInputRequest {
        text: text.into(),
        origin: None,
    }
}

/// #12897: explicit warn mode (#13308: no longer the default) delivers a
/// relay with no task over HTTP and MCP, and both answers carry `warning`.
/// Test: this function IS the test.
#[tokio::test]
async fn relay_without_task_warns_over_http_and_mcp() {
    let text = "hello control";
    let shown = format!("● Working…\n❯ {text}\n");
    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, _fake, id) = active_session(&root, EMPTY_BOX, &shown).await;
    set_warn(&root);

    let outcome = send_core(&state, &id, relay(text)).await;
    let body = json_body(&outcome);
    assert_eq!(outcome.status, 200, "{body}");
    assert_eq!(body["sent"], serde_json::json!(true), "{body}");
    assert!(
        body["warning"]
            .as_str()
            .is_some_and(|w| w.contains("Task: <id>")),
        "{body}"
    );

    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, _fake, id) = active_session(&root, EMPTY_BOX, &shown).await;
    set_warn(&root);
    let value = crate::daemon::mcp_session::session_send(&state, &id, text)
        .await
        .expect("send");
    assert_eq!(value["sent"], serde_json::json!(true), "{value}");
    assert!(value["warning"].is_string(), "{value}");
}

/// #12897: refuse mode answers 409 `task_id_missing` over HTTP and
/// `sent: false` over MCP, and the tmux layer sees no call.
/// Test: this function IS the test.
#[tokio::test]
async fn relay_without_task_is_refused_over_http_and_mcp() {
    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, fake, id) = active_session(&root, EMPTY_BOX, EMPTY_BOX).await;
    set_refuse(&root);

    let outcome = send_core(&state, &id, relay("hello control")).await;
    let body = json_body(&outcome);
    assert_eq!(outcome.status, 409, "{body}");
    assert_eq!(body["sent"], serde_json::json!(false), "{body}");
    assert_eq!(body["submit_state"], "task_id_missing", "{body}");
    assert!(
        body["reason"]
            .as_str()
            .is_some_and(|r| r.contains("Task: <id>")),
        "{body}"
    );
    assert!(body["error"].is_string(), "{body}");

    let value = crate::daemon::mcp_session::session_send(&state, &id, "Task: ti-G01 go")
        .await
        .expect("a refusal is a verdict");
    assert_eq!(value["sent"], serde_json::json!(false), "{value}");
    assert_eq!(value["submit_state"], "task_id_missing", "{value}");
    assert!(value["reason"].is_string(), "{value}");
    assert_eq!(tmux_calls(&fake), 0, "the tmux layer saw a call");
}

/// #12897: refuse mode delivers a relay that names a ledger task, and the body
/// carries no `warning` key, as before.
/// Test: this function IS the test.
#[tokio::test]
async fn relay_with_task_is_delivered_in_refuse_mode_without_warning() {
    let text = "Task: zz-T00@0101 rebase";
    let root = tempfile::TempDir::new().expect("tempdir");
    let shown = format!("● Working…\n❯ {text}\n");
    let (state, _fake, id) = active_session(&root, EMPTY_BOX, &shown).await;
    set_refuse(&root);

    let outcome = send_core(&state, &id, relay(text)).await;
    let body = json_body(&outcome);
    assert_eq!(outcome.status, 200, "{body}");
    assert_eq!(body["submit_state"], "submitted", "{body}");
    assert!(body.get("warning").is_none(), "{body}");
}

/// #13308: a config.toml the daemon cannot use takes the refuse default, never
/// warn: HTTP answers 409 and MCP `sent: false`, nothing is typed, and both
/// answers name the fault; neither claims the file says "warn".
/// Test: this function IS the test.
#[tokio::test]
async fn a_broken_config_is_named_in_the_http_and_mcp_warning() {
    let text = "hello control";
    let shown = format!("● Working…\n❯ {text}\n");
    let broken = "[pm]\ntask_ref_mode = \"Refuse\"\n";
    let named = |w: &serde_json::Value| {
        w.as_str().is_some_and(|w| {
            w.contains("could not be used") && w.contains("Refuse") && !w.contains("is \"warn\"")
        })
    };

    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, fake, id) = active_session(&root, EMPTY_BOX, &shown).await;
    std::fs::write(root.path().join("config.toml"), broken).expect("write config");
    let outcome = send_core(&state, &id, relay(text)).await;
    let body = json_body(&outcome);
    assert_eq!(outcome.status, 409, "{body}");
    assert_eq!(body["submit_state"], "task_id_missing", "{body}");
    assert!(named(&body["warning"]), "{body}");
    assert_eq!(tmux_calls(&fake), 0, "the tmux layer saw a call");

    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, _fake, id) = active_session(&root, EMPTY_BOX, &shown).await;
    std::fs::write(root.path().join("config.toml"), broken).expect("write config");
    let value = crate::daemon::mcp_session::session_send(&state, &id, text)
        .await
        .expect("a refusal is a verdict");
    assert_eq!(value["sent"], serde_json::json!(false), "{value}");
    assert_eq!(value["submit_state"], "task_id_missing", "{value}");
    assert!(named(&value["warning"]), "{value}");
}

/// #12897: a dotted-key `refuse` refuses over HTTP, as the `[pm]` table form does.
/// Test: this function IS the test.
#[tokio::test]
async fn a_dotted_key_refuse_is_refused_over_http() {
    let root = tempfile::TempDir::new().expect("tempdir");
    let (state, fake, id) = active_session(&root, EMPTY_BOX, EMPTY_BOX).await;
    std::fs::write(
        root.path().join("config.toml"),
        "pm.task_ref_mode = \"refuse\"\n",
    )
    .expect("write config");
    let outcome = send_core(&state, &id, relay("hello control")).await;
    assert_eq!(outcome.status, 409, "{}", json_body(&outcome));
    assert_eq!(tmux_calls(&fake), 0, "the tmux layer saw a call");
}

/// #12897: in refuse mode `origin: "owner"` delivers with no task; an
/// unknown origin is a 400 that touches no pane.
/// Test: this function IS the test.
#[tokio::test]
async fn owner_origin_is_exempt_and_unknown_origin_is_400() {
    let text = "hello control";
    let root = tempfile::TempDir::new().expect("tempdir");
    let shown = format!("● Working…\n❯ {text}\n");
    let (state, fake, id) = active_session(&root, EMPTY_BOX, &shown).await;
    set_refuse(&root);

    let bogus = SendInputRequest {
        text: text.into(),
        origin: Some("architect".into()),
    };
    let outcome = send_core(&state, &id, bogus).await;
    assert_eq!(outcome.status, 400);
    assert_eq!(tmux_calls(&fake), 0, "a 400 touches no pane");

    let owner = SendInputRequest {
        text: text.into(),
        origin: Some("owner".into()),
    };
    let outcome = send_core(&state, &id, owner).await;
    let body = json_body(&outcome);
    assert_eq!(outcome.status, 200, "{body}");
    assert_eq!(body["submit_state"], "submitted", "{body}");
    assert!(body.get("warning").is_none(), "{body}");
}
