//! Tests for the router's admission check (#14699).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;

use super::*;

/// One admitted call: the peer pid the check saw, and the method.
type Seen = (Option<u32>, String);

/// Records every call and refuses methods named `deny*`; rewrites `n`.
#[derive(Clone, Default)]
struct Recorder {
    seen: Arc<Mutex<Vec<Seen>>>,
}

#[async_trait]
impl RpcAdmission for Recorder {
    async fn admit(
        &self,
        peer: Option<RequestPeer>,
        method: &str,
        params: &mut Value,
    ) -> Result<(), RpcError> {
        self.seen
            .lock()
            .expect("lock")
            .push((peer.map(|p| p.pid), method.to_string()));
        if method.starts_with("deny") {
            return Err(RpcError::new(-32004, "palace not found: b"));
        }
        if let Some(obj) = params.as_object_mut() {
            obj.insert("n".into(), json!(7));
        }
        Ok(())
    }
}

/// Unary `echo` and `deny_echo`, a fallback, and a `tokens` stream.
fn router(recorder: &Recorder) -> RpcRouter {
    struct Echo;
    #[async_trait]
    impl RpcFallback for Echo {
        async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
            Ok(json!({ "fallback": method, "params": params }))
        }
    }
    RpcRouter::new()
        .typed("echo", |v: Value| async move { Ok::<_, RpcError>(v) })
        .typed("deny_echo", |v: Value| async move { Ok::<_, RpcError>(v) })
        .typed_stream("tokens", |_v: Value| async move {
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            let _ = tx.send(Ok(json!("t0"))).await;
            Ok::<_, RpcError>(rx)
        })
        .fallback(Echo)
        .admission(recorder.clone())
}

/// One request over a real socket pair through [`handle_connection`].
async fn exchange(router: RpcRouter, request: Value) -> Vec<Value> {
    let (client, server) = UnixStream::pair().expect("pair");
    let serve = tokio::spawn(handle_connection(
        server,
        Arc::new(router),
        RpcServeOptions::default(),
    ));
    let (mut read, mut write) = client.into_split();
    let mut bytes = serde_json::to_vec(&request).expect("encode");
    bytes.push(b'\n');
    write.write_all(&bytes).await.expect("write");
    let mut raw = Vec::new();
    read.read_to_end(&mut raw).await.expect("read");
    let _ = serve.await;
    raw.split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).expect("frame"))
        .collect()
}

fn request(method: &str, stream: bool) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": {}, "stream": stream })
}

/// Why: the check must see every route, with the pid read at accept.
/// What: a unary method, the fallback and a stream each pass the check once
/// with this process's pid; a direct `dispatch` passes it with no peer.
/// Test: itself.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn admission_runs_before_every_route_and_sees_the_accept_peer() {
    let recorder = Recorder::default();
    exchange(router(&recorder), request("echo", false)).await;
    exchange(router(&recorder), request("unrouted", false)).await;
    exchange(router(&recorder), request("tokens", true)).await;
    let direct = serde_json::to_vec(&request("echo", false)).expect("encode");
    router(&recorder).dispatch(&direct).await;
    let me = Some(std::process::id());
    let seen = recorder.seen.lock().expect("lock").clone();
    assert_eq!(
        seen,
        vec![
            (me, "echo".to_string()),
            (me, "unrouted".to_string()),
            (me, "tokens".to_string()),
            (None, "echo".to_string()),
        ]
    );
}

/// Why: a refused request must run no handler and answer in the caller's
/// shape, so a streaming client reads a terminal frame, not a hang.
/// Test: itself.
#[tokio::test]
async fn admission_refusal_is_a_terminal_stream_frame_for_a_stream_request() {
    let recorder = Recorder::default();
    let unary = exchange(router(&recorder), request("deny_echo", false)).await;
    assert_eq!(unary.len(), 1, "{unary:?}");
    assert_eq!(unary[0]["error"]["code"], json!(-32004), "{unary:?}");
    assert!(unary[0].get("result").is_none_or(Value::is_null));
    let streamed = exchange(router(&recorder), request("deny_tokens", true)).await;
    let last = streamed.last().expect("a terminal frame");
    assert_eq!(last["error"]["code"], json!(-32004), "{streamed:?}");
    assert_eq!(last["error"]["message"], json!("palace not found: b"));
}

/// Why: a check that narrows a request (a palace set) hands the handler the
/// narrowed params, never the caller's.
/// Test: itself.
#[tokio::test]
async fn admission_may_rewrite_the_params_the_handler_receives() {
    let recorder = Recorder::default();
    let answer = exchange(router(&recorder), request("echo", false)).await;
    assert_eq!(answer[0]["result"], json!({ "n": 7 }), "{answer:?}");
    let fallback = exchange(router(&recorder), request("other", false)).await;
    assert_eq!(fallback[0]["result"]["params"], json!({ "n": 7 }));
}
