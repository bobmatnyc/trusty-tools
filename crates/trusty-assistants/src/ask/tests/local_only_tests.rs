//! `[ask] local_only = true`, over a loopback stub runtime (#14751).
//!
//! Why: the issue's acceptance criteria — a local runtime answers, remote
//! and default models are refused (the briefing model included), no tool
//! that reaches the network is offered, a failed local request makes no
//! other call, and the mode is off by default.
//! What: each stub is an axum server on an ephemeral loopback port that logs
//! every request body and answers one fixed reply. The engine's own adapter
//! is a [`Scripted`]; every engine here is built WITHOUT the Lemonade route
//! flag, so a local-only ask reaches the stub only through the mode itself.
//! No real runtime, no model start, no address off this machine.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Scripted, empty_servers, instance, text};
use crate::agents::FALLBACK_MODEL;
use crate::ask::lemonade::route_adapter;
use crate::ask::local_only::LOCAL_TOOLS;
use crate::ask::web_search::WEB_SEARCH_TOOL_NAME;
use crate::ask::{AskEngine, AskError, AskKind, AskOrigin, AskSettings, TurnLog};
use crate::assistants::{AssistantHome, AssistantHomeConfig};

/// Every request body one stub received.
type Seen = Arc<Mutex<Vec<Value>>>;

/// Serve `answer` to every request on a loopback port; returns the API root
/// (`http://127.0.0.1:<port>/v1`) and the request log.
async fn local_stub(answer: &'static str) -> (String, Seen) {
    use axum::Router;
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    let app = Router::new().fallback(move |body: String| {
        let log = Arc::clone(&log);
        async move {
            let body = serde_json::from_str(&body).unwrap_or(Value::Null);
            log.lock().unwrap().push(body);
            axum::Json(json!({
                "id": "local-1",
                "model": "served",
                "choices": [{
                    "message": { "role": "assistant", "content": answer },
                    "finish_reason": "stop"
                }]
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/v1"), seen)
}

/// Append `table` to `home`'s `config.toml`.
fn add_table(home: &AssistantHome, table: &str) {
    let mut body = std::fs::read_to_string(home.config_path()).unwrap();
    body.push_str(table);
    std::fs::write(home.config_path(), body).unwrap();
}

/// A local-only `[ask]` table on `base`.
fn local_table(base: &str) -> String {
    format!("[ask]\nlocal_only = true\nmodel = \"lemonade/local-m\"\nbase_url = \"{base}\"\n")
}

/// An engine for `home` on `own` with NO Lemonade route flag, as a CLI ask.
fn engine(home: &AssistantHome, own: &Arc<Scripted>, tmp: &tempfile::TempDir) -> AskEngine {
    AskEngine::new(home.clone(), own.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
}

fn settings(toml_text: &str) -> AskSettings {
    toml::from_str::<AssistantHomeConfig>(toml_text)
        .expect("parse")
        .ask
}

/// The refused key, or `None` when the table resolves.
fn refused_key(toml_text: &str, kind: AskKind) -> Option<&'static str> {
    match settings(toml_text).resolve_for(Path::new("config.toml"), kind) {
        Ok(_) => None,
        Err(AskError::InvalidSetting { key, .. }) => Some(key),
        Err(other) => panic!("expected InvalidSetting, got {other}"),
    }
}

/// A `servers.toml` naming one `trusty-search` stdio server whose script
/// only touches the returned marker; the marker exists once it was started.
fn search_stub(tmp: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let marker = tmp.path().join("trusty-search.started");
    let script = tmp.path().join("trusty-search.sh");
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    let servers = tmp.path().join("servers.toml");
    std::fs::write(
        &servers,
        format!(
            "[[servers]]\nname = \"trusty-search\"\n[servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
            script.display().to_string()
        ),
    )
    .unwrap();
    (servers, marker)
}

/// The tool names in one OpenAI-style request body; none is an empty list.
fn body_tools(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Criteria 1 and 3: the loopback runtime answers the ask, the engine's own
/// adapter gets nothing, and no tool outside [`LOCAL_TOOLS`] is offered.
#[tokio::test]
async fn a_local_only_ask_is_answered_by_the_loopback_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let (base, seen) = local_stub("Hello from this machine.").await;
    add_table(&home, &local_table(&base));
    let own = Arc::new(Scripted::new(vec![]));

    let answer = engine(&home, &own, &tmp).ask("hi").await.unwrap();

    assert_eq!(answer, "Hello from this machine.");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "exactly one local request: {seen:?}");
    assert_eq!(seen[0]["model"], "local-m");
    let offered = body_tools(&seen[0]);
    assert!(
        offered.iter().all(|t| LOCAL_TOOLS.contains(&t.as_str())),
        "only local tools are offered: {offered:?}"
    );
    assert!(!offered.iter().any(|t| t == WEB_SEARCH_TOOL_NAME));
    assert!(own.requests().is_empty(), "no other provider was asked");
}

/// Criterion 2, briefing path: a brief runs on `brief_model` at the same
/// loopback address, and never on the engine's own adapter.
#[tokio::test]
async fn a_local_only_brief_is_answered_by_the_loopback_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let (base, seen) = local_stub("Your brief.").await;
    add_table(
        &home,
        &format!("{}brief_model = \"lemonade/brief-m\"\n", local_table(&base)),
    );
    let own = Arc::new(Scripted::new(vec![]));

    let answer = engine(&home, &own, &tmp)
        .with_kind(AskKind::Brief)
        .ask("brief me")
        .await
        .unwrap();

    assert_eq!(answer, "Your brief.");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["model"], "brief-m");
    assert!(own.requests().is_empty());
}

/// Criteria 2 and 3: under the mode, a cloud model, the implicit default
/// model, a cloud brief model, an env-routed local model and any non-loopback
/// address are each refused, naming the key.
#[test]
fn remote_models_and_addresses_are_refused() {
    let on = "[ask]\nlocal_only = true\n";
    let local = "model = \"lemonade/m\"\n";
    let loopback = "base_url = \"http://127.0.0.1:8000/v1\"\n";
    let cases: Vec<(String, AskKind, &str)> = vec![
        // No model: the crate's cloud default is never chosen.
        (format!("{on}{loopback}"), AskKind::Ask, "model"),
        (on.to_string(), AskKind::Brief, "model"),
        (
            format!("{on}model = \"bedrock/x\"\n"),
            AskKind::Ask,
            "model",
        ),
        (
            format!("{on}model = \"{FALLBACK_MODEL}\"\n"),
            AskKind::Ask,
            "model",
        ),
        // `local/` follows a process-wide host variable, not this table.
        (
            format!("{on}model = \"local/llama\"\n"),
            AskKind::Ask,
            "model",
        ),
        // The briefing model, refused for every kind.
        (
            format!("{on}{local}brief_model = \"bedrock/opus\"\n{loopback}"),
            AskKind::Brief,
            "brief_model",
        ),
        (
            format!("{on}{local}brief_model = \"openrouter/x\"\n{loopback}"),
            AskKind::Ask,
            "brief_model",
        ),
        (format!("{on}{local}"), AskKind::Ask, "base_url"),
        (
            format!("{on}{local}base_url = \"https://api.openai.com/v1\"\n"),
            AskKind::Ask,
            "base_url",
        ),
        (
            format!("{on}{local}base_url = \"http://10.0.0.5:8000/v1\"\n"),
            AskKind::Ask,
            "base_url",
        ),
        (
            format!("{on}{local}base_url = \"http://localhost.example.com/v1\"\n"),
            AskKind::Ask,
            "base_url",
        ),
        (
            format!("{on}{local}base_url = \"http://[2001:db8::1]:8000/v1\"\n"),
            AskKind::Ask,
            "base_url",
        ),
    ];
    for (table, kind, key) in cases {
        assert_eq!(refused_key(&table, kind), Some(key), "{table}");
    }
}

/// Criterion 2: loopback addresses resolve, carrying the mode.
#[test]
fn loopback_addresses_are_accepted() {
    for base in [
        "http://127.0.0.1:8000/v1",
        "http://127.8.9.10/v1",
        "http://localhost:11434/v1",
        "http://[::1]:8000/v1",
    ] {
        let table =
            format!("[ask]\nlocal_only = true\nmodel = \"lemonade/m\"\nbase_url = \"{base}\"\n");
        let limits = settings(&table)
            .resolve_for(Path::new("config.toml"), AskKind::Brief)
            .unwrap_or_else(|e| panic!("{base}: {e}"));
        assert!(limits.local_only, "{base}");
        assert_eq!(limits.model, "lemonade/m");
    }
}

/// Criterion 2: a refused setting ends the ask before any request.
#[tokio::test]
async fn a_refused_setting_makes_no_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_table(&home, "[ask]\nlocal_only = true\n");
    let own = Arc::new(Scripted::new(vec![text("must not be used")]));

    let err = engine(&home, &own, &tmp).ask("hi").await.unwrap_err();

    assert!(
        matches!(err, AskError::InvalidSetting { key: "model", .. }),
        "{err:?}"
    );
    assert!(own.requests().is_empty(), "no default provider was asked");
}

/// Criterion 3: a local-only home spawns no MCP server, not even an
/// allowlisted one.
#[tokio::test]
async fn a_local_only_ask_starts_no_mcp_server() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let (base, _seen) = local_stub("ok").await;
    add_table(&home, &local_table(&base));
    let (servers, marker) = search_stub(&tmp);
    let own = Arc::new(Scripted::new(vec![]));

    AskEngine::new(home, own.clone())
        .with_mcp_config(servers)
        .ask("hi")
        .await
        .unwrap();

    assert!(!marker.exists(), "no MCP server is started");
    assert!(own.requests().is_empty());
}

/// Criterion 4: a local runtime that does not answer, or answers an error,
/// fails the ask plainly; the engine's own adapter is never asked and no
/// answer is logged.
#[tokio::test]
async fn a_failed_local_runtime_fails_plainly_with_no_other_call() {
    use axum::Router;
    use axum::http::StatusCode;
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let erroring = {
        let app = Router::new().fallback(|| async { (StatusCode::NOT_FOUND, "model not loaded") });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    };
    for addr in [closed, erroring] {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        let base = format!("http://{addr}/v1");
        add_table(&home, &local_table(&base));
        let own = Arc::new(Scripted::new(vec![text("must not be used")]));

        let err = engine(&home, &own, &tmp).ask("hi").await.unwrap_err();

        assert!(matches!(err, AskError::Loop(_)), "{addr}: {err:?}");
        assert!(err.to_string().contains(&base), "names the address: {err}");
        assert!(own.requests().is_empty(), "{addr}: no fallback provider");
        assert!(TurnLog::for_home(&home).load().unwrap().turns.is_empty());
    }
}

/// Criterion 5: absent or `false`, the mode is off; the default model still
/// resolves and the engine's own adapter answers with its usual tools.
#[tokio::test]
async fn the_mode_is_off_by_default() {
    for table in ["", "[ask]\nlocal_only = false\n"] {
        let limits = settings(table)
            .resolve_for(Path::new("config.toml"), AskKind::Ask)
            .unwrap();
        assert!(!limits.local_only, "{table:?}");
        assert_eq!(limits.model, FALLBACK_MODEL, "{table:?}");
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let own = Arc::new(Scripted::new(vec![text("from the usual client")]));

    let answer = engine(&home, &own, &tmp).ask("hi").await.unwrap();

    assert_eq!(answer, "from the usual client");
    let requests = own.requests();
    assert_eq!(requests.len(), 1);
    let offered: Vec<String> = requests[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    assert!(
        offered.iter().any(|t| t == WEB_SEARCH_TOOL_NAME),
        "the usual tools stay offered: {offered:?}"
    );
}

/// Criterion 3, by construction: the local-only route builds a client with
/// no proxy; the plain `lemonade/` route keeps its client unchanged.
#[test]
fn a_local_only_adapter_ignores_every_proxy() {
    let base = "http://127.0.0.1:1/v1";
    assert!(route_adapter(base, true).unwrap().is_proxy_free());
    assert!(!route_adapter(base, false).unwrap().is_proxy_free());
}

/// The daemon gap: one engine, one shared MCP set, the mode switched on, off
/// and on again in `config.toml`. Each ask follows the file as it stands,
/// with no restart: no server while on, the servers again once off.
#[tokio::test]
async fn a_running_engine_follows_the_mode_with_no_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let original = std::fs::read_to_string(home.config_path()).unwrap();
    let (base, seen) = local_stub("local answer").await;
    let (servers, marker) = search_stub(&tmp);
    let own = Arc::new(Scripted::new(vec![text("from the usual client")]));
    let engine = AskEngine::new(home.clone(), own.clone()).with_mcp_config(servers);
    let set_config = |table: &str| {
        std::fs::write(home.config_path(), format!("{original}{table}")).unwrap();
    };

    set_config(&local_table(&base));
    assert_eq!(engine.ask("one").await.unwrap(), "local answer");
    assert!(!marker.exists(), "on: no MCP server is started");

    set_config("");
    assert_eq!(engine.ask("two").await.unwrap(), "from the usual client");
    assert!(
        marker.exists(),
        "off: the servers load again, with no restart"
    );

    std::fs::remove_file(&marker).unwrap();
    set_config(&local_table(&base));
    assert_eq!(engine.ask("three").await.unwrap(), "local answer");
    assert!(!marker.exists(), "on again: nothing is started");
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(
        own.requests().len(),
        1,
        "only the off ask used the usual client"
    );
}

/// Review finding: the mode comes from the caller's one read of
/// `config.toml`, never from a second read inside the MCP load. The file says
/// one thing and the caller another; the caller wins both ways.
#[tokio::test]
async fn mcp_tools_takes_the_mode_from_the_caller() {
    for (file_on, caller_on) in [(true, false), (false, true)] {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        if file_on {
            add_table(&home, &local_table("http://127.0.0.1:1/v1"));
        }
        let (servers, marker) = search_stub(&tmp);
        let own = Arc::new(Scripted::new(vec![]));
        let engine = AskEngine::new(home, own).with_mcp_config(servers);
        let root = engine.project_root().unwrap();

        let set = engine.mcp_tools_for(&root, caller_on).await.unwrap();

        assert_eq!(
            marker.exists(),
            !caller_on,
            "file local_only={file_on}, caller local_only={caller_on}"
        );
        if caller_on {
            assert!(set.diagnostics().statuses.is_empty(), "nothing loaded");
        }
    }
}

/// Review finding: a local runtime that answers with a redirect to another
/// host is not followed; the ask fails plainly, at once, naming the local
/// address, and no other provider is asked.
#[tokio::test]
async fn a_redirect_from_the_local_runtime_is_not_followed() {
    use axum::http::{StatusCode, header};
    // RFC 5737 TEST-NET-1: never routed; a followed redirect would stall here.
    let remote = "http://192.0.2.1:9/v1/chat/completions";
    let app = axum::Router::new()
        .fallback(move || async move { (StatusCode::FOUND, [(header::LOCATION, remote)], "") });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}/v1");
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_table(&home, &local_table(&base));
    let own = Arc::new(Scripted::new(vec![text("must not be used")]));

    let eng = engine(&home, &own, &tmp);
    let asked = eng.ask("hi");
    let err = tokio::time::timeout(std::time::Duration::from_secs(10), asked)
        .await
        .expect("the redirect is not followed")
        .unwrap_err();

    assert!(matches!(err, AskError::Loop(_)), "{err:?}");
    assert!(
        err.to_string().contains(&base),
        "names the local address: {err}"
    );
    assert!(!err.to_string().contains("192.0.2.1"), "{err}");
    assert!(own.requests().is_empty(), "no other provider was asked");
}
