//! `[ask] local_only` ignores every proxy variable (#14751).
//!
//! Why: criterion 3 — a proxy set in the environment must not carry a
//! local-only request off this machine. The proxy variables are process-wide,
//! so this check runs in its own test binary with one test, and no other test
//! can see them.
//! What: every proxy variable names a closed loopback port and `NO_PROXY` is
//! removed. The proxy-free adapter reaches a loopback stub; the default
//! adapter, which honours the proxy, fails on the same stub, so the check
//! can fail.
//! Test: this file IS the test surface.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use trusty_assistants::ask::lemonade::LemonadeAdapter;
use trusty_code::llm::{ChatMessage, ChatRequest, InferenceAdapter};

// #14751: the process-start HOME sandbox, as every test target installs it
// (`tests/bin_spawn_guard.rs`). It runs before `main` and scrubs no proxy
// variable, so the proxy variables this test sets stay as set.
mod common;

/// Every proxy variable reqwest reads, in both spellings.
const PROXY_VARS: &[&str] = &[
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// A loopback stub that answers every request; returns its API root and a
/// request count.
async fn local_stub() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&hits);
    let app = axum::Router::new().fallback(move || {
        let count = Arc::clone(&count);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            axum::Json(json!({
                "id": "local-1",
                "model": "served",
                "choices": [{
                    "message": { "role": "assistant", "content": "local answer" },
                    "finish_reason": "stop"
                }]
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/v1"), hits)
}

/// #14751: with every proxy variable on a dead address, the local-only
/// adapter still reaches the loopback stub; the default adapter does not.
#[tokio::test]
async fn local_only_ask_ignores_a_dead_proxy() {
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    // SAFETY: the only test in this binary; nothing else reads the environment.
    unsafe {
        for var in PROXY_VARS {
            std::env::set_var(var, &dead);
        }
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");
    }
    let (base, hits) = local_stub().await;
    let request = ChatRequest::new("lemonade/m", vec![ChatMessage::user("hi")]);

    let free = LemonadeAdapter::without_proxy(&base).unwrap();
    assert!(free.is_proxy_free());
    let response = free.chat(&request).await.expect("the stub answers");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "{response:?}");

    let proxied = LemonadeAdapter::new(&base).unwrap();
    assert!(!proxied.is_proxy_free());
    let err = proxied.chat(&request).await.unwrap_err();
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "the default adapter went through the dead proxy: {err}"
    );
}
