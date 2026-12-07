//! The `lemonade/` route over a loopback Lemonade stub (#12453 M1.4).
//!
//! Why: acceptance line M1.4 — "`[ask] model` for Lemonade answers once with
//! a base address set per assistant; a failure names the address tried."
//! What: each stub is an axum server on an ephemeral loopback port that logs
//! every request (method, path, JSON body) and answers one fixed reply. The
//! engine's own adapter is a [`Scripted`] with no replies, so any request
//! that reaches it fails the test.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::llm::DispatchingLlmClient;
use trusty_code::task::mock_llm::EchoLlmClient;
use trusty_common::inference::providers::local::LOCAL_HOST_ENV;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::lemonade::routes;
use crate::ask::{ABOUT_ME_TOOL_NAME, AskEngine, AskError, AskKind, AskSettings, TurnLog};
use crate::assistants::{AssistantHome, AssistantHomeConfig};
use crate::channels::credentials::test_env::EnvVarGuard;

/// `(method, path, JSON body)` of every request one stub received.
type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

/// Serve `answer` to every request on a loopback port; returns the API root
/// (`http://127.0.0.1:<port>/api/v1`) and the request log.
async fn lemonade_stub(answer: &'static str) -> (String, Seen) {
    use axum::Router;
    use axum::http::{Method, Uri};
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    let app = Router::new().fallback(move |method: Method, uri: Uri, body: String| {
        let log = Arc::clone(&log);
        async move {
            let body = serde_json::from_str(&body).unwrap_or(Value::Null);
            log.lock()
                .unwrap()
                .push((method.to_string(), uri.path().to_string(), body));
            axum::Json(json!({
                "id": "lemonade-1",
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
    (format!("http://{addr}/api/v1"), seen)
}

/// Append `table` to `home`'s `config.toml`.
fn add_ask_table(home: &AssistantHome, table: &str) {
    let mut body = std::fs::read_to_string(home.config_path()).unwrap();
    body.push_str(table);
    std::fs::write(home.config_path(), body).unwrap();
}

/// A Lemonade-routing engine for `home` whose own adapter is `fallback`.
fn engine(home: &AssistantHome, fallback: &Arc<Scripted>, tmp: &tempfile::TempDir) -> AskEngine {
    AskEngine::new(home.clone(), fallback.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_lemonade_route()
}

fn settings(toml_text: &str) -> AskSettings {
    toml::from_str::<AssistantHomeConfig>(toml_text)
        .expect("parse")
        .ask
}

/// The resolved base address, or the refused key and its message.
fn resolve(toml_text: &str, kind: AskKind) -> Result<Option<String>, (&'static str, String)> {
    let err = match settings(toml_text).resolve_for(Path::new("config.toml"), kind) {
        Ok(limits) => return Ok(limits.base_url),
        Err(err) => err,
    };
    match &err {
        AskError::InvalidSetting { key, .. } => Err((*key, err.to_string())),
        other => panic!("expected InvalidSetting, got {other}"),
    }
}

/// Criterion 1: one ask sends exactly one `POST <addr>/chat/completions`
/// with the prefix stripped, and returns that server's answer.
#[tokio::test]
async fn one_ask_posts_once_to_the_configured_address() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let (base, seen) = lemonade_stub("Hello from Lemonade.").await;
    add_ask_table(
        &home,
        &format!("[ask]\nmodel = \"lemonade/Qwen3-4B-GGUF\"\nbase_url = \"{base}/\"\n"),
    );
    let fallback = Arc::new(Scripted::new(vec![]));

    let answer = engine(&home, &fallback, &tmp).ask("hi").await.unwrap();

    assert_eq!(answer, "Hello from Lemonade.");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "exactly one request: {seen:?}");
    let (method, path, body) = &seen[0];
    assert_eq!(method, "POST");
    assert_eq!(path, "/api/v1/chat/completions");
    assert_eq!(body["model"], "Qwen3-4B-GGUF");
    assert!(
        fallback.requests().is_empty(),
        "no other provider was asked"
    );
}

/// Criterion 2: two instances with different addresses each reach their own
/// server within one process, concurrently, with `OLLAMA_HOST` pointing at a
/// dead third address.
#[tokio::test]
#[serial_test::serial]
async fn two_instances_reach_their_own_servers() {
    let _ollama = EnvVarGuard::set(LOCAL_HOST_ENV, "http://127.0.0.1:9");
    let (tmp_a, tmp_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (home_a, home_b) = (instance(&tmp_a), instance(&tmp_b));
    let (base_a, seen_a) = lemonade_stub("answer A").await;
    let (base_b, seen_b) = lemonade_stub("answer B").await;
    add_ask_table(
        &home_a,
        &format!("[ask]\nmodel = \"lemonade/model-a\"\nbase_url = \"{base_a}\"\n"),
    );
    add_ask_table(
        &home_b,
        &format!("[ask]\nmodel = \"lemonade/model-b\"\nbase_url = \"{base_b}\"\n"),
    );
    let fallback = Arc::new(Scripted::new(vec![]));
    let (engine_a, engine_b) = (
        engine(&home_a, &fallback, &tmp_a),
        engine(&home_b, &fallback, &tmp_b),
    );

    let (a, b) = tokio::join!(engine_a.ask("hi"), engine_b.ask("hi"));

    assert_eq!(a.unwrap(), "answer A");
    assert_eq!(b.unwrap(), "answer B");
    for (seen, model) in [(seen_a, "model-a"), (seen_b, "model-b")] {
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{model}: {seen:?}");
        assert_eq!(seen[0].2["model"], model);
    }
    assert!(fallback.requests().is_empty());
}

/// Criterion 3: a closed port fails the ask with an error naming the exact
/// address; nothing reaches the engine's own adapter or the `OLLAMA_HOST`
/// server, and no answer is logged.
#[tokio::test]
#[serial_test::serial]
async fn a_closed_port_fails_naming_the_address() {
    let (ollama, ollama_seen) = lemonade_stub("from ollama").await;
    let _ollama = EnvVarGuard::set(LOCAL_HOST_ENV, ollama.trim_end_matches("/api/v1"));
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let base = format!("http://{closed}/api/v1");
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(
        &home,
        &format!("[ask]\nmodel = \"lemonade/m\"\nbase_url = \"{base}\"\n"),
    );
    let fallback = Arc::new(Scripted::new(vec![text("must not be used")]));

    let err = engine(&home, &fallback, &tmp).ask("hi").await.unwrap_err();

    assert!(matches!(err, AskError::Loop(_)), "{err:?}");
    let message = err.to_string();
    assert!(
        message.contains(&format!("Lemonade server at {base} ")),
        "{message}"
    );
    assert!(fallback.requests().is_empty(), "no fallback provider");
    assert!(
        ollama_seen.lock().unwrap().is_empty(),
        "OLLAMA_HOST untouched"
    );
    assert!(TurnLog::for_home(&home).load().unwrap().turns.is_empty());
}

/// Criterion 4: a `lemonade/` model with no `base_url` is a typed error
/// naming the key, raised before any request.
#[tokio::test]
async fn a_lemonade_model_without_base_url_is_refused() {
    for (table, kind) in [
        ("[ask]\nmodel = \"lemonade/m\"\n", AskKind::Ask),
        (
            "[ask]\nmodel = \"lemonade/m\"\nbase_url = \"  \"\n",
            AskKind::Ask,
        ),
        ("[ask]\nbrief_model = \"lemonade/m\"\n", AskKind::Brief),
        ("[ask]\nbrief_model = \"lemonade/m\"\n", AskKind::Ask),
    ] {
        let (key, message) = resolve(table, kind).unwrap_err();
        assert_eq!(key, "base_url", "{table}");
        assert!(message.contains("`[ask] base_url`"), "{message}");
        assert!(message.contains("missing"), "{message}");
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmodel = \"lemonade/m\"\n");
    let fallback = Arc::new(Scripted::new(vec![text("must not be used")]));
    let err = engine(&home, &fallback, &tmp).ask("hi").await.unwrap_err();
    assert!(
        matches!(
            err,
            AskError::InvalidSetting {
                key: "base_url",
                ..
            }
        ),
        "{err:?}"
    );
    assert!(fallback.requests().is_empty());
}

/// Criterion 5: a value that is not an http(s) URL with a host, or that
/// carries userinfo, a query or a fragment, is refused; the userinfo value is
/// never repeated.
#[test]
fn a_bad_base_url_is_refused_without_echoing_it() {
    for bad in [
        "not a url",
        "ftp://127.0.0.1:8000/api/v1",
        "file:///tmp/socket",
        "http://owner:sentinel-value@127.0.0.1:8000/api/v1",
        "http://sentinel-value@127.0.0.1:8000/api/v1",
        "http://127.0.0.1:8000/api/v1?q=sentinel-value",
        "http://127.0.0.1:8000/api/v1#sentinel-value",
    ] {
        let table = format!("[ask]\nmodel = \"lemonade/m\"\nbase_url = \"{bad}\"\n");
        let (key, message) = resolve(&table, AskKind::Ask).unwrap_err();
        assert_eq!(key, "base_url", "{bad}");
        assert!(!message.contains("sentinel-value"), "{message}");
    }
    let (_, message) = resolve(
        "[ask]\nmodel = \"lemonade/\"\nbase_url = \"http://127.0.0.1:8000/api/v1\"\n",
        AskKind::Ask,
    )
    .unwrap_err();
    assert!(message.contains("no model id"), "{message}");
}

/// Criterion 5: `base_url` with no `lemonade/` model is an error naming both
/// keys, never ignored.
#[test]
fn base_url_without_a_lemonade_model_names_both_keys() {
    for table in [
        "[ask]\nbase_url = \"http://127.0.0.1:8000/api/v1\"\n",
        "[ask]\nmodel = \"openai/gpt-4o\"\nbase_url = \"http://127.0.0.1:8000/api/v1\"\n",
        "[ask]\nmodel = \"ollama/qwen3\"\nbase_url = \"http://127.0.0.1:8000/api/v1\"\n",
    ] {
        let (key, message) = resolve(table, AskKind::Ask).unwrap_err();
        assert_eq!(key, "base_url", "{table}");
        assert!(message.contains("`[ask] base_url`"), "{message}");
        assert!(message.contains("`[ask] model`"), "{message}");
    }
}

/// The address is kept as written, less a trailing slash, and only for an
/// ask whose model is `lemonade/`; `brief_model` shares it.
#[test]
fn base_url_is_carried_only_for_a_lemonade_model() {
    let both = "[ask]\nmodel = \"lemonade/a\"\nbrief_model = \"lemonade/b\"\n\
                base_url = \"https://lemonade.lan:8000/api/v1/\"\n";
    for kind in [AskKind::Ask, AskKind::Brief] {
        assert_eq!(
            resolve(both, kind).unwrap().as_deref(),
            Some("https://lemonade.lan:8000/api/v1"),
            "{kind}"
        );
    }
    let brief_only = "[ask]\nmodel = \"openai/gpt-4o\"\nbrief_model = \"lemonade/b\"\n\
                      base_url = \"http://127.0.0.1:8000/api/v1\"\n";
    assert_eq!(resolve(brief_only, AskKind::Ask).unwrap(), None);
    assert_eq!(
        resolve(brief_only, AskKind::Brief).unwrap().as_deref(),
        Some("http://127.0.0.1:8000/api/v1")
    );
    assert_eq!(
        resolve("[ask]\nmodel = \"openai/gpt-4o\"\n", AskKind::Ask).unwrap(),
        None
    );
}

/// Criterion 6: only trusty-code's real client routes Lemonade; a mock or an
/// injected adapter receives the `lemonade/` model itself, and `about_me`
/// names the provider `lemonade`.
#[tokio::test]
async fn only_the_real_client_routes_lemonade() {
    assert!(routes(&DispatchingLlmClient::new()));
    assert!(!routes(&EchoLlmClient::new()));
    assert!(!routes(&Scripted::new(vec![])));

    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(
        &home,
        "[ask]\nmodel = \"lemonade/m\"\nbase_url = \"http://127.0.0.1:9/api/v1\"\n",
    );
    let llm = Arc::new(Scripted::new(vec![
        tool_call(ABOUT_ME_TOOL_NAME, json!({})),
        text("done"),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .ask("hi")
        .await
        .unwrap();
    assert_eq!(answer, "done");
    assert_eq!(llm.requests()[0].model, "lemonade/m");
    let tool_reply = llm.requests()[1]
        .messages
        .iter()
        .find(|m| m.role == "tool")
        .and_then(|m| m.content.clone())
        .expect("tool reply");
    let out: Value = serde_json::from_str(&tool_reply).expect("json");
    assert_eq!(out["model"]["provider"], "lemonade");
}
