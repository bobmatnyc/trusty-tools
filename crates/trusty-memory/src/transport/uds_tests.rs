//! The daemon's wire behaviour, over a real socket (#6286).
//!
//! Why a real socket rather than `build_router(…).dispatch(frame)` alone: the
//! router answers the question "what does this method return", and the socket
//! answers "does a client that dials this path get it" — including the bind,
//! the peer check, the frame budget, the concurrency and the unlink. The web
//! tests this file replaces drove an in-process axum router and could not ask
//! the second question at all.
//!
//! What is deliberately gone with the HTTP surface, and not replaced: the
//! same-origin write guard (nothing to guard on a 0600 socket in a 0700
//! directory), the `/sse` broadcast, the embedded-asset fallback route, the
//! `…/memories` path alias, and every assertion of the form "is route X
//! registered" — a listener with no paths cannot be asked.
//!
//! Test naming: `rpc_*` for the wire, `stream_*` for `memory.chat`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::mpsc::Sender;
use tokio::sync::oneshot;
use trusty_common::uds::server::{CODE_METHOD_NOT_FOUND, RpcResponse};
use trusty_common::uds::{
    UdsRpcError, send_framed_request_capped, send_framed_stream_request_capped,
    verify_socket_for_connect,
};
use trusty_common::{ChatEvent, ChatMessage, ChatProvider, ToolDef};

use super::{
    FOLDED_METHODS, MAX_FRAME_BYTES, METHOD_HEALTH, STREAM_METHODS, build_router,
    dispatcher_method_count, serve_with_shutdown, socket_path,
};
use crate::AppState;

/// How long a test waits on one call. Generous for a loaded machine; a local
/// socket answers in microseconds.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Build a fresh `AppState` rooted in an ephemeral tempdir, with NO chat
/// provider.
///
/// The tempdir is leaked so the directory outlives the borrow without the test
/// holding it; tests are short and the process reaps it.
///
/// #6315: pinning the provider is the fix, not a convenience.
/// [`AppState::chat_provider`] reads the developer's real
/// `~/.trusty-memory/config.toml` and probes a live Ollama on
/// `localhost:11434`, so on a machine that has either one `memory.chat` opened
/// a real LLM stream and the assertions below described that machine rather
/// than this crate. Two shapes of the same failure were reported: a `tool_call`
/// item where an error frame was expected, and — when the model was slower than
/// [`CALL_TIMEOUT`] — `Timeout { timeout: 20s }`.
fn test_state() -> AppState {
    test_state_with_chat_provider(None)
}

/// [`test_state`], with `provider` pinned as the resolved chat provider.
///
/// Why (#6315): `AppState::chat_provider` is a `OnceCell`, so seeding it before
/// first use is what makes provider selection a stated premise instead of a
/// property of the machine the suite runs on. `None` means "no provider
/// configured"; `Some(_)` hands `memory.chat` a stub whose behaviour the test
/// chooses.
fn test_state_with_chat_provider(provider: Option<Arc<dyn ChatProvider>>) -> AppState {
    // #6315: the server logs why it drops a connection —
    // `uds rpc connection failed; nothing was answered` — and with no subscriber
    // installed that line went nowhere, so a client-side `Socket is not
    // connected` was all anyone had to go on. `warn` by default, `RUST_LOG`
    // raises it, and `try_init` keeps it idempotent across the module.
    trusty_common::init_tracing(0);
    // Seed the process-wide `retrieval::shared_embedder()` cell with the mock.
    // Under `cargo nextest run` each test gets a virgin cell and would
    // otherwise reach for the real ONNX model and fail on the HuggingFace
    // download — the #4413 defect class. Idempotent, so calling it from the one
    // fixture every test uses is free and order-independent.
    crate::engine::retrieval::seed_shared_embedder_with_mock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    std::mem::forget(tmp);
    // #88: bypass the project-slug enforcement gate so a test can create a
    // palace without a real project root on disk.
    // SAFETY: every test in this process wants the same idempotent "1".
    unsafe {
        std::env::set_var("TRUSTY_SKIP_PALACE_ENFORCEMENT", "1");
    }
    let state = AppState::new(root);
    // #911: flip past the warming preflight so handlers run.
    state.set_ready();
    // #6315: seed the cell before anything can call `chat_provider()`, so the
    // auto-detect that reads `$HOME` and dials `localhost:11434` never runs.
    state
        .chat_provider
        .set(provider)
        .unwrap_or_else(|_| panic!("a fresh AppState's chat provider cell must be unset"));
    state
}

/// One request frame for `method`.
fn frame(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// A running daemon on a temp socket, and the handle that stops it.
struct Daemon {
    socket: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    joined: Option<tokio::task::JoinHandle<()>>,
}

impl Daemon {
    /// Bind a temp socket, serve `state` on it, and wait until it answers a
    /// hardened dial.
    ///
    /// #6315: the gate asks for what a client needs, not for connectability.
    /// `socket_is_serving` is a bare `connect`, and `bind_hardened` binds before
    /// it chmods, so a probe landing in that window reports the daemon ready
    /// while the socket is still `0755`; the first real call then dies in
    /// `connect_hardened` with `socket is mode 0755, not 0600`. Requiring
    /// `verify_socket_for_connect` in the same iteration closes the window.
    ///
    /// The gate also no longer gives up quietly. It used to fall through after
    /// 200 misses and let the failure surface 20 seconds later as a client
    /// timeout on the first call, which is the shape #6315 was reported in.
    async fn start(state: AppState) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let socket = tmp.path().join("sockets").join("trusty-memory.sock");
        std::mem::forget(tmp);
        let (stop, shutdown) = oneshot::channel::<()>();
        let serve_socket = socket.clone();
        // #6315: the serve error was discarded, so a refused bind was silent.
        let failure = Arc::new(std::sync::Mutex::new(None::<String>));
        let serve_failure = Arc::clone(&failure);
        let joined = tokio::spawn(async move {
            if let Err(e) = serve_with_shutdown(state, &serve_socket, async {
                let _ = shutdown.await;
            })
            .await
            {
                *serve_failure.lock().expect("serve failure slot") = Some(format!("{e:#}"));
            }
        });

        // Poll rather than sleep a fixed interval: the bind is fast but a
        // loaded machine is not, and a fixed wait is either flaky or slow.
        let mut ready = false;
        for _ in 0..200 {
            if trusty_common::uds::socket_is_serving(&socket, Duration::from_millis(200)).await
                && verify_socket_for_connect(&socket).is_ok()
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            ready,
            "daemon never became dialable at {}: {}",
            socket.display(),
            failure
                .lock()
                .expect("serve failure slot")
                .clone()
                .unwrap_or_else(|| "the serve task reported no error".to_string()),
        );

        Self {
            socket,
            stop: Some(stop),
            joined: Some(joined),
        }
    }

    fn socket(&self) -> &Path {
        &self.socket
    }

    /// Dial, send one frame, read one back.
    ///
    /// #6667: a dial that fails, or a first write that fails, is retried until
    /// [`CALL_TIMEOUT`] rather than failing the test. Under a full
    /// `--no-fail-fast` run one to three of these tests died with
    /// `write request frame to …/trusty-memory.sock: Socket is not connected
    /// (os error 57)`, a different set each run, each passing on its own. Every
    /// test here binds its own socket under its own tempdir, so the reported
    /// "tests share the daemon socket" is not what happened — the dial returned
    /// a stream the kernel had not finished connecting because the server's
    /// accept task had not been scheduled, and the immediate write then found
    /// no peer.
    ///
    /// Retrying is sound rather than papering over, and the reason is narrow:
    /// [`UdsRpcError::Dial`] and [`UdsRpcError::Write`] both prove NOTHING
    /// reached the peer, so a fresh dial repeats no request and can duplicate
    /// no side effect. `Write` earns that claim only because #8267 narrowed it
    /// to the `write_all` + `flush` phase — a failure there leaves the peer
    /// without a newline-terminated frame, so it never dispatches. The
    /// half-close phase moved to [`UdsRpcError::HalfClose`], which is EXCLUDED
    /// here: the frame is already on the wire by then and the daemon may have
    /// executed it. Every other variant — `NoResponse` above all — means the
    /// frame was sent, and those still fail the test on the first occurrence.
    async fn call(&self, method: &str, params: Value) -> RpcResponse {
        /// Whether this failure proves the request frame never reached the peer.
        fn nothing_was_written(e: &UdsRpcError) -> bool {
            match e {
                UdsRpcError::Dial { .. } | UdsRpcError::Write { .. } => true,
                UdsRpcError::ConnectRetriesExhausted { source, .. } => nothing_was_written(source),
                _ => false,
            }
        }

        let deadline = tokio::time::Instant::now() + CALL_TIMEOUT;
        loop {
            let sent = send_framed_request_capped(
                &self.socket,
                &frame(1, method, params.clone()),
                CALL_TIMEOUT,
                MAX_FRAME_BYTES,
            )
            .await;
            match sent {
                Ok(response) => return response,
                // #8267: the shared client now retries a transient dial itself,
                // and reports exhaustion as `ConnectRetriesExhausted` wrapping
                // the last attempt. `nothing_was_written` sees through that
                // wrapper; matching the bare variants would panic on the very
                // failure this loop exists to absorb.
                Err(ref e) if nothing_was_written(e) && tokio::time::Instant::now() < deadline => {
                    tracing::warn!(
                        method,
                        error = %e,
                        "nothing was written; redialling (#6667)"
                    );
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => panic!("call {method}: {e}"),
            }
        }
    }

    /// Call and unwrap the success half, naming the error if there is one.
    async fn ok(&self, method: &str, params: Value) -> Value {
        let response = self.call(method, params).await;
        match (response.result, response.error) {
            (Some(result), _) => result,
            (None, Some(e)) => panic!("{method} failed: {} ({})", e.message, e.code),
            (None, None) => panic!("{method} answered neither result nor error"),
        }
    }

    /// Stop the daemon and wait for its task to finish.
    async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(joined) = self.joined.take() {
            let _ = tokio::time::timeout(Duration::from_secs(10), joined).await;
        }
    }
}

// ---------------------------------------------------------------------------
// The method table
// ---------------------------------------------------------------------------

/// Why: `FOLDED_METHODS` is what a consumer outside this crate reads to learn
/// the surface, and a name that is documented but not registered fails at the
/// consumer rather than here. The reverse — registered but undocumented —
/// leaves a method nothing can discover.
/// Test: itself.
#[tokio::test]
async fn rpc_router_registers_every_documented_method() {
    let router = build_router(test_state());
    let registered: Vec<&str> = router.method_names().collect();
    let mut documented = FOLDED_METHODS.to_vec();
    documented.sort_unstable();
    assert_eq!(
        registered, documented,
        "FOLDED_METHODS must equal what build_router registers"
    );
    // Sorted for the same reason `documented` is: the router keeps its names in
    // a `BTreeMap`, so it reports them in name order rather than registration
    // order, and pinning the constant's declaration order would only make the
    // next addition fail on where it was written.
    let streams: Vec<&str> = router.stream_names().collect();
    let mut documented_streams = STREAM_METHODS.to_vec();
    documented_streams.sort_unstable();
    assert_eq!(
        streams, documented_streams,
        "STREAM_METHODS must equal what build_router registers"
    );
}

/// Why: a folded name that collided with a dispatcher name would shadow it —
/// registered methods win over the fallback — and the shadowing would be
/// silent. The `memory.` prefix keeps the two sets disjoint by construction;
/// this is what stops a later addition breaking that by accident.
/// Test: itself.
#[tokio::test]
async fn rpc_folded_names_do_not_collide_with_dispatcher_names() {
    let dispatcher = crate::transport::rpc::method_names();
    for folded in FOLDED_METHODS.iter().chain(STREAM_METHODS) {
        assert!(
            !dispatcher.contains(folded),
            "{folded} is registered AND routed by the dispatcher; the folded \
             registration would silently shadow it"
        );
    }
}

/// Why: nothing else reports how large the fallback's half of the surface is —
/// `RpcRouter::method_names` cannot see it, which is the point of the seam. A
/// count that silently fell to zero would mean the dispatcher was mounted and
/// empty, and every tool call would answer `method_not_found` at runtime.
/// Test: itself.
#[test]
fn rpc_reports_the_dispatcher_surface_size() {
    assert!(
        dispatcher_method_count() >= 30,
        "the dispatcher routes the whole tool surface; got {}",
        dispatcher_method_count()
    );
}

/// Why: the dispatcher's own names must be reachable THROUGH the fallback, not
/// merely present in a list. `palace_list` against a fresh state is the
/// cheapest arm that proves a real call landed — it returns an empty array
/// rather than an error.
/// Test: itself.
// #12757: pin test runtime workers so parallel tests don't each spawn a core-sized runtime
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_dispatcher_method_answers_through_the_fallback() {
    let daemon = Daemon::start(test_state()).await;
    let result = daemon.ok("palace_list", json!({})).await;
    assert!(
        result["palaces"]
            .as_array()
            .expect("palace_list returns {palaces: []}")
            .is_empty(),
        "a fresh state lists zero palaces, got {result}"
    );
    daemon.shutdown().await;
}

/// Why: a name neither half serves must be refused with the dispatcher's own
/// code rather than the router's, because the fallback is consulted first and
/// its refusal is what crosses the wire.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_reports_method_not_found_for_an_unknown_method() {
    let daemon = Daemon::start(test_state()).await;
    let response = daemon.call("definitely_not_a_method", json!({})).await;
    let error = response.error.expect("an unknown method must be refused");
    assert_eq!(error.code, CODE_METHOD_NOT_FOUND);
    assert!(
        error.message.contains("definitely_not_a_method"),
        "the refusal must name what was asked for: {}",
        error.message
    );
    daemon.shutdown().await;
}

/// Why (#14699): the scope builder resolved the data dir a second time and,
/// when that failed, mounted no gate, so `build_router` served every palace
/// unscoped. The builder now takes the dir the daemon already resolved.
/// What: an enforce `scope.toml` in a temp data dir, the builder given that
/// dir, then `palace_list` (External only) from a call with no peer. The gate
/// must refuse it and audit the deny under that dir; with no gate it answers.
/// Test: itself.
#[tokio::test]
async fn rpc_scope_gate_mounts_from_the_given_data_dir() {
    let data = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        data.path().join(crate::scope::SCOPE_CONFIG_FILE),
        "mode = \"enforce\"\n",
    )
    .expect("write scope.toml");
    let state = test_state().with_scope_from_data_dir(data.path());
    let engine = state
        .scope
        .engine
        .clone()
        .expect("the scope gate must mount");
    assert_eq!(engine.mode(), crate::scope::ScopeMode::Enforce);

    let router = build_router(state);
    let request = frame(1, "palace_list", json!({}));
    let bytes = serde_json::to_vec(&request).expect("encode frame");
    let response = router.dispatch(&bytes).await;
    let error = response
        .error
        .expect("an unbound caller must be refused palace_list in enforce mode");
    assert_eq!(
        error.code,
        crate::scope::CODE_SCOPE_REFUSED,
        "{}",
        error.message
    );

    let audit = data
        .path()
        .join("logs")
        .join(crate::scope::SCOPE_AUDIT_FILE);
    let lines = std::fs::read_to_string(&audit).expect("the gate audits under the given dir");
    assert!(lines.contains("\"verdict\":\"deny\""), "{lines}");
}

// ---------------------------------------------------------------------------
// Folded methods
// ---------------------------------------------------------------------------

/// Why: `memory.status` takes no arguments, so a caller legitimately sends no
/// `params` at all — which arrives as `null`. A plain unit struct refuses
/// `null`, which is why `NoParams` exists; without it every console poll would
/// answer `invalid_params`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_status_answers_with_no_params() {
    let daemon = Daemon::start(test_state()).await;
    let bare = send_framed_request_capped::<_, RpcResponse>(
        daemon.socket(),
        &json!({"jsonrpc": "2.0", "id": 1, "method": "memory.status"}),
        CALL_TIMEOUT,
        MAX_FRAME_BYTES,
    )
    .await
    .expect("status with absent params");
    let result = bare.result.expect("status must answer");
    assert!(result["version"].is_string());
    assert_eq!(result["palace_count"], 0);
    daemon.shutdown().await;
}

/// Why: `memory.health` is the method the console connector and `tctl`'s probe
/// dial by literal. It must answer without `?probe=true`'s expensive ONNX
/// round-trip — the cheap path is what a 1-second poll uses (#1101) — and it
/// must report the socket rather than the TCP address it used to (#6286).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_health_answers_over_a_real_socket() {
    let daemon = Daemon::start(test_state()).await;
    let result = daemon.ok(METHOD_HEALTH, json!({})).await;
    assert_eq!(result["status"], "ok");
    assert!(result["version"].is_string());
    assert!(
        result.get("addr").is_none(),
        "the TCP address field retired with the listener: {result}"
    );
    assert!(
        result["socket"]
            .as_str()
            .is_some_and(|s| s.ends_with(".sock")),
        "health must name the socket it serves: {result}"
    );
    daemon.shutdown().await;
}

/// Why: `memory.config` is what the settings panel pre-fills from, and the one
/// thing it must never do is echo the OpenRouter key.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_config_reports_whether_a_key_is_set_without_echoing_it() {
    let daemon = Daemon::start(test_state()).await;
    let result = daemon.ok("memory.config", json!({})).await;
    assert!(result["openrouter_configured"].is_boolean());
    assert!(result["model"].is_string());
    assert!(
        result.get("openrouter_api_key").is_none(),
        "the key must never cross the wire: {result}"
    );
    daemon.shutdown().await;
}

/// Why: the drawer trio is the folded surface's only write path, and a create
/// that did not round-trip through list would leave the migration untested at
/// exactly the point it matters. This also covers the params reshape: the
/// palace id used to be a path segment and is now a field.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_drawer_create_list_and_delete_round_trip() {
    let state = test_state();
    let palace = seed_palace(&state, "alpha");
    let daemon = Daemon::start(state).await;

    let created = daemon
        .ok(
            "memory.drawer_create",
            json!({"palace_id": palace, "content": "a folded drawer for the round trip"}),
        )
        .await;
    let drawer_id = created["id"]
        .as_str()
        .expect("create returns an id")
        .to_string();

    let listed = daemon
        .ok("memory.drawers_list", json!({"palace_id": palace}))
        .await;
    assert!(
        listed.to_string().contains(&drawer_id),
        "the created drawer must be listed: {listed}"
    );

    let deleted = daemon
        .ok(
            "memory.drawer_delete",
            json!({"palace_id": palace, "drawer_id": drawer_id}),
        )
        .await;
    assert_eq!(
        deleted["deleted"], true,
        "delete answers a body, not the former 204: {deleted}"
    );
    daemon.shutdown().await;
}

/// Why: attribution used to arrive in `X-Trusty-Client-*` headers, and a
/// JSON-RPC frame has no header channel. If the fields did not move into
/// `params`, every write from the console would be attributed to the daemon's
/// own environment — the exact thing DOC-53 §4.3 forbids.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_drawer_create_attributes_the_caller_it_was_given() {
    let state = test_state();
    let palace = seed_palace(&state, "attributed");
    let daemon = Daemon::start(state).await;

    daemon
        .ok(
            "memory.drawer_create",
            json!({
                "palace_id": palace,
                "content": "attributed to a caller that named itself",
                "client": "trusty-console",
                "workstream": "feat-6286",
            }),
        )
        .await;

    let listed = daemon
        .ok("memory.drawers_list", json!({"palace_id": palace}))
        .await
        .to_string();
    assert!(
        listed.contains("feat-6286"),
        "the caller's workstream must reach the drawer's tags: {listed}"
    );
    daemon.shutdown().await;
}

/// Why: #5231 — deleting a drawer id nobody has must be a refusal a caller can
/// act on, not a silent success. `-32004` is that refusal on this wire.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_drawer_delete_reports_not_found_for_an_unknown_id() {
    let state = test_state();
    let palace = seed_palace(&state, "missing-drawer");
    let daemon = Daemon::start(state).await;
    let response = daemon
        .call(
            "memory.drawer_delete",
            json!({"palace_id": palace, "drawer_id": uuid::Uuid::new_v4().to_string()}),
        )
        .await;
    let error = response.error.expect("an absent drawer must be refused");
    assert_eq!(error.code, crate::transport::CODE_NOT_FOUND);
    daemon.shutdown().await;
}

/// Why (#13438 criteria 1, 2): `memory.drawer_get` reads a stored drawer back
/// over the socket, and after `memory_forget` answers `found: false` — a
/// success, not an error.
/// Test: itself. Fails while the route is unbound (`-32601`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_drawer_get_reads_a_drawer_then_misses_it_after_a_forget() {
    let state = test_state();
    let palace = seed_palace(&state, "getme");
    let daemon = Daemon::start(state).await;
    let content = "a folded drawer read back by its id";
    let created = daemon
        .ok(
            "memory.drawer_create",
            json!({"palace_id": palace, "content": content}),
        )
        .await;
    let drawer_id = created["id"].as_str().expect("an id").to_string();

    let got = daemon
        .ok(
            "memory.drawer_get",
            json!({"palace_id": palace, "drawer_id": drawer_id}),
        )
        .await;
    assert_eq!(got["found"], true, "{got}");
    assert_eq!(got["drawer"]["drawer_id"], json!(drawer_id), "{got}");
    assert_eq!(got["drawer"]["content"], json!(content), "{got}");

    let forgotten = daemon
        .ok(
            "memory_forget",
            json!({"palace": palace, "drawer_id": drawer_id}),
        )
        .await;
    assert_eq!(forgotten["status"], "deleted", "{forgotten}");

    let missed = daemon
        .ok(
            "memory.drawer_get",
            json!({"palace_id": palace, "drawer_id": drawer_id}),
        )
        .await;
    assert_eq!(missed["found"], false, "{missed}");
    assert!(missed["drawer"].is_null(), "{missed}");
    daemon.shutdown().await;
}

/// Why (#13438 criterion 5): only an id absent from an opened palace is a
/// miss. An unparsable id and an absent palace answer errors, never
/// `found: false`.
/// Test: itself. Fails while the route is unbound (`-32601` on both).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_drawer_get_reports_a_bad_id_and_an_absent_palace_as_errors() {
    let state = test_state();
    let palace = seed_palace(&state, "getbad");
    let daemon = Daemon::start(state).await;

    let bad_id = daemon
        .call(
            "memory.drawer_get",
            json!({"palace_id": palace, "drawer_id": "not-a-uuid"}),
        )
        .await;
    assert!(bad_id.result.is_none(), "{:?}", bad_id.result);
    let error = bad_id.error.expect("an unparsable id must be an error");
    assert_eq!(
        error.code,
        trusty_common::uds::server::CODE_INVALID_PARAMS,
        "{}",
        error.message
    );

    let absent = daemon
        .call(
            "memory.drawer_get",
            json!({"palace_id": "no-such-palace", "drawer_id": uuid::Uuid::new_v4().to_string()}),
        )
        .await;
    assert!(absent.result.is_none(), "{:?}", absent.result);
    let error = absent.error.expect("an absent palace must be an error");
    assert_eq!(
        error.code,
        crate::transport::CODE_NOT_FOUND,
        "{}",
        error.message
    );
    daemon.shutdown().await;
}

/// Why (#13438): the read-by-id is a socket method for first-party clients,
/// not a tool. It must be in the folded table and absent from what
/// `tools/list` shows a model.
/// Test: itself. Fails until `FOLDED_METHODS` lists `memory.drawer_get`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_drawer_get_is_folded_and_not_a_model_tool() {
    assert!(
        FOLDED_METHODS.contains(&"memory.drawer_get"),
        "FOLDED_METHODS must list memory.drawer_get"
    );
    let daemon = Daemon::start(test_state()).await;
    let listed = daemon.ok("tools/list", json!({})).await;
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .expect("a tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names.is_empty(), "{listed}");
    assert!(
        !names
            .iter()
            .any(|n| n.contains("drawer_get") || *n == "memory_get"),
        "the read-by-id must not be listed to models: {names:?}"
    );
    daemon.shutdown().await;
}

/// Why: `memory.palace_get` names a palace by id, and #5549 (ADR-0045) turns on
/// telling a genuine absence apart from an open that failed. An id nobody has
/// is the absence half.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_palace_get_reports_not_found_for_an_unknown_id() {
    let daemon = Daemon::start(test_state()).await;
    let response = daemon
        .call("memory.palace_get", json!({"palace_id": "no-such-palace"}))
        .await;
    let error = response.error.expect("an absent palace must be refused");
    assert_eq!(error.code, crate::transport::CODE_NOT_FOUND);
    daemon.shutdown().await;
}

/// Why (#10989): tm's decommission reaches the unload only over the socket,
/// so the route itself is pinned: the handle is released, the data stays.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_palace_unload_releases_the_handle_over_the_socket() {
    let state = test_state();
    let root = state.data_root.clone();
    let id = crate::engine::palace::PalaceId::new("unload-me");
    state
        .registry
        .create_palace(
            &root,
            crate::engine::palace::Palace {
                id: id.clone(),
                name: "unload-me".to_string(),
                description: None,
                created_at: chrono::Utc::now(),
                data_dir: root.join("unload-me"),
            },
        )
        .expect("create palace");
    state.registry.open_palace(&root, &id).expect("open");
    let daemon = Daemon::start(state.clone()).await;
    let result = daemon
        .call("memory.palace_unload", json!({"palace_id": "unload-me"}))
        .await
        .result
        .expect("unload answers a result");
    assert_eq!(result["unloaded"], true, "{result}");
    assert_eq!(result["data_kept"], true, "{result}");
    assert_eq!(result["was_resident"], true, "{result}");
    assert!(state.registry.peek(&id).is_none(), "the handle is released");
    assert!(
        root.join("unload-me").join("palace.json").exists(),
        "data kept"
    );
    daemon.shutdown().await;
}

/// Why (#9751): the former REST methods answered a missing palace with the
/// daemon's own path (`palace metadata missing at <root>/…/palace.json`). On the
/// wire the refusal names the id and the existing palace ids, capped at 20 with
/// a count, and no path — for the palace lookup (`memory.palace_get`). The
/// per-prompt read `memory.drawers_list` answers the bare message.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_missing_palace_is_named_with_existing_palaces_and_no_path() {
    let state = test_state();
    let root = state.data_root.clone();
    crate::engine::palace_not_found_tests::seed_listed_palaces(&root, 25);
    let daemon = Daemon::start(state).await;
    // `memory.drawers_list` reads through the service `open_handle`, the
    // per-prompt read path: bare message, no list (#9751).
    let bare = daemon
        .call("memory.drawers_list", json!({"palace_id": "ghost-palace"}))
        .await
        .error
        .expect("an absent palace must be refused");
    assert_eq!(bare.code, crate::transport::CODE_NOT_FOUND);
    assert_eq!(bare.message, "palace not found: ghost-palace");
    for method in ["memory.palace_get"] {
        let response = daemon
            .call(method, json!({"palace_id": "ghost-palace"}))
            .await;
        let error = response.error.expect("an absent palace must be refused");
        assert_eq!(error.code, crate::transport::CODE_NOT_FOUND, "{method}");
        crate::engine::palace_not_found_tests::assert_listed_absence(
            &format!("[{method}] {}", error.message),
            &root,
            "ghost-palace",
            25,
        );
    }
    daemon.shutdown().await;
}

/// Why: `memory.palaces_list` is what replaces the monitor's N-call
/// `memory.palace_get` fan-out, so it has to answer one row per palace WITH
/// real counts — not the placeholder zeros the retired `GET /api/v1/palaces`
/// reported for any palace that was not already resident (#4640). A row whose
/// counts were peeked rather than measured is the defect this method exists to
/// close.
/// What: seeds two palaces, writes a drawer into one through the folded create,
/// and asserts both appear with the write reflected in the counts.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_palaces_list_reports_counts_per_palace() {
    let state = test_state();
    let written = seed_palace(&state, "roster-one");
    let empty = seed_palace(&state, "roster-two");
    let daemon = Daemon::start(state).await;

    daemon
        .ok(
            "memory.drawer_create",
            json!({
                "palace_id": written,
                "content": "a drawer the roster has to count",
                "force": true,
            }),
        )
        .await;

    let result = daemon.ok("memory.palaces_list", json!({})).await;
    let rows = result["palaces"]
        .as_array()
        .expect("palaces_list answers a palaces array");
    assert_eq!(rows.len(), 2, "one row per palace: {result}");

    let row = rows
        .iter()
        .find(|r| r["id"] == written.as_str())
        .expect("the written palace is listed");
    assert!(row["error"].is_null(), "a readable palace carries no error");
    assert_eq!(
        row["palace"]["drawer_count"], 1,
        "the count must be a measurement, not a peeked zero: {row}"
    );

    let row = rows
        .iter()
        .find(|r| r["id"] == empty.as_str())
        .expect("the empty palace is listed");
    assert!(row["error"].is_null());
    assert_eq!(row["palace"]["drawer_count"], 0);
}

/// Why: the fan-out this replaces dropped a palace whose call failed at
/// `debug!`, so the panel could report a palace COUNT above fewer rows than
/// that with nothing saying which were missing. The row type carries an error
/// field so that cannot recur, and this is what proves the field is reachable
/// rather than decorative.
/// What: seeds a palace, then makes its data directory unopenable by replacing
/// it with a regular file, and asserts the palace still appears — with `palace`
/// absent and `error` set.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_palaces_list_reports_an_unreadable_palace_rather_than_dropping_it() {
    let state = test_state();
    let good = seed_palace(&state, "roster-good");

    // Created through a SEPARATE registry so `state.registry` never caches its
    // handle: `create_palace` registers the handle it just opened, and a
    // resident handle is returned without touching disk, so a palace seeded the
    // usual way cannot be made to fail an open at all.
    let broken = seed_palace_off_registry(&state, "roster-broken");

    // The registry lists the palace from its `palace.json`, then reads
    // `identity.txt` on the way to opening its stores. Leaving the metadata
    // intact and putting a DIRECTORY where that file belongs makes the read
    // fail with `EISDIR` — the palace is listed and cannot be opened, which is
    // the shape a permissions problem or a jammed redb lock produces, without
    // needing either.
    let dir = state.data_root.join(&broken);
    std::fs::create_dir_all(dir.join("identity.txt")).expect("wedge the palace identity");

    let daemon = Daemon::start(state).await;
    let result = daemon.ok("memory.palaces_list", json!({})).await;
    let rows = result["palaces"]
        .as_array()
        .expect("palaces_list answers a palaces array");
    assert_eq!(
        rows.len(),
        2,
        "an unreadable palace must still be a row: {result}"
    );

    let row = rows
        .iter()
        .find(|r| r["id"] == broken.as_str())
        .expect("the wedged palace is listed");
    assert!(
        row["error"].is_string(),
        "the row must carry why it could not be read: {row}"
    );
    assert!(
        row["palace"].is_null(),
        "a failed read must not become a row of zeros: {row}"
    );

    let row = rows
        .iter()
        .find(|r| r["id"] == good.as_str())
        .expect("the healthy palace is unaffected");
    assert!(row["error"].is_null());
}

/// Why (#6155): the counting sweep opens every palace, which on a 93-palace
/// install took 8.5-11 s and blew the console's 30 s bridge budget often enough
/// that `/tools/memory` sat on "Loading palaces…". `counts: false` has to be a
/// genuinely different code path — a version that still opened each palace and
/// merely discarded the numbers would read identically on the wire and fix
/// nothing.
/// What: the instrument is a palace that CANNOT be opened. It is created off
/// `state.registry` so no handle is resident, then a directory is put where its
/// `identity.txt` belongs, exactly as
/// `rpc_palaces_list_reports_an_unreadable_palace_rather_than_dropping_it` does.
/// Under `counts: true` that palace reports an error; under `counts: false` it
/// must report none, because an open that never happens cannot fail. The
/// registry is empty afterwards, which is the same claim from the other side.
/// Test: itself. It fails on a `counts: false` that still opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_palaces_list_without_counts_does_not_open_a_cold_palace() {
    let state = test_state();
    let cold = seed_palace_off_registry(&state, "roster-cold");
    let dir = state.data_root.join(&cold);
    std::fs::create_dir_all(dir.join("identity.txt")).expect("wedge the palace identity");

    let observed = state.clone();
    let daemon = Daemon::start(state).await;

    let fast = daemon
        .ok("memory.palaces_list", json!({"counts": false}))
        .await;
    let row = fast["palaces"]
        .as_array()
        .expect("palaces_list answers a palaces array")
        .iter()
        .find(|r| r["id"] == cold.as_str())
        .expect("the cold palace is listed")
        .clone();
    assert!(
        row["error"].is_null(),
        "an open that never happened cannot fail — this row opened the palace: {row}"
    );
    assert_eq!(
        row["palace"]["name"], "roster-cold",
        "the fast roster still has to carry names: {row}"
    );
    assert_eq!(
        row["palace"]["cached"],
        json!(false),
        "a peeked row must say its counts are unknown (#4637): {row}"
    );
    assert!(
        observed.registry.list().is_empty(),
        "the fast path must leave the registry cold: {:?}",
        observed.registry.list()
    );

    // The same palace under the default: now it IS opened, and the open fails.
    let counted = daemon.ok("memory.palaces_list", json!({})).await;
    let row = counted["palaces"]
        .as_array()
        .expect("palaces_list answers a palaces array")
        .iter()
        .find(|r| r["id"] == cold.as_str())
        .expect("the cold palace is listed")
        .clone();
    assert!(
        row["error"].is_string(),
        "the counting path opens, so the wedged palace must report why: {row}"
    );
    daemon.shutdown().await;
}

/// Why (#6155): `trusty_common`'s monitor and trusty-mpm's health TUI both send
/// `{}` and need measured counts. A `counts` field that defaulted to `false`
/// would turn every one of their rows into an unexplained `—` with no error and
/// no wire change to point at.
/// What: `{}` and `null` — the two shapes the pre-#6155 `NoParams` accepted —
/// must both still open the palace and report its real drawer count.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_palaces_list_defaults_to_counting() {
    let state = test_state();
    let id = seed_palace(&state, "roster-default");
    let daemon = Daemon::start(state).await;
    daemon
        .ok(
            "memory.drawer_create",
            json!({"palace_id": id, "content": "one drawer", "force": true}),
        )
        .await;

    for params in [json!({}), Value::Null] {
        let result = daemon.ok("memory.palaces_list", params.clone()).await;
        let row = result["palaces"]
            .as_array()
            .expect("palaces_list answers a palaces array")
            .iter()
            .find(|r| r["id"] == id.as_str())
            .expect("the palace is listed")
            .clone();
        assert_eq!(
            row["palace"]["drawer_count"], 1,
            "params {params} must still count: {row}"
        );
        assert_eq!(row["palace"]["cached"], json!(true), "{row}");
    }
    daemon.shutdown().await;
}

/// Why: the clamp is what stops a caller pulling a whole graph by asking for
/// one page, and it used to live in the axum extractor layer that is gone. A
/// clamp that did not survive the move would be invisible until a palace was
/// large enough to matter.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_kg_all_clamps_an_absurd_limit() {
    let state = test_state();
    let palace = seed_palace(&state, "kg-clamp");
    let daemon = Daemon::start(state).await;
    // The assertion is that the call is ANSWERED rather than refused or
    // unbounded: a fresh palace has no triples, so the page is empty either
    // way, and what is under test is that `usize::MAX` does not reach the
    // store.
    let result = daemon
        .ok(
            "memory.kg_all",
            json!({"palace_id": palace, "limit": 1_000_000_000_u64}),
        )
        .await;
    assert!(result.is_array(), "kg_all answers an array: {result}");
    daemon.shutdown().await;
}

/// Why: `direction` is the one KG param with a closed vocabulary, and a value
/// outside it used to be a 400. Silently defaulting to `both` would answer a
/// question the caller did not ask.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_kg_graph_neighbors_refuses_a_bad_direction() {
    let state = test_state();
    let palace = seed_palace(&state, "kg-direction");
    let daemon = Daemon::start(state).await;
    let response = daemon
        .call(
            "memory.kg_graph_neighbors",
            json!({"palace_id": palace, "node": "n", "direction": "sideways"}),
        )
        .await;
    let error = response.error.expect("a bad direction must be refused");
    assert_eq!(error.code, trusty_common::uds::server::CODE_INVALID_PARAMS);
    assert!(
        error.message.contains("sideways"),
        "the refusal must name what was sent: {}",
        error.message
    );
    daemon.shutdown().await;
}

/// Why: #466 — content the background worker would drop must be refused
/// synchronously, or the caller is told the memory was stored when it was not.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_remember_async_rejects_short_content() {
    let daemon = Daemon::start(test_state()).await;
    let response = daemon
        .call("memory.remember_async", json!({"content": "too short"}))
        .await;
    let error = response.error.expect("short content must be refused");
    assert_eq!(error.code, trusty_common::uds::server::CODE_INVALID_PARAMS);
    assert!(
        error.message.contains("too short"),
        "the refusal must say why: {}",
        error.message
    );
    daemon.shutdown().await;
}

/// Why: the contract is one-way — the method answers `queued` before the write
/// has happened — so the only thing that proves the queue is real is observing
/// the drawer afterwards. A method that validated its input and then dropped it
/// would pass every other assertion in this file.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_remember_async_queues_and_persists() {
    let state = test_state();
    let palace = seed_palace(&state, "queued");
    let daemon = Daemon::start(state).await;

    let queued = daemon
        .ok(
            "memory.remember_async",
            json!({
                "palace": palace,
                "content": "the fire and forget path really does persist this",
            }),
        )
        .await;
    assert_eq!(queued["status"], "queued");

    // The write runs on a detached task, so poll rather than assert once. The
    // budget is generous because the dispatch goes through the embedder.
    let mut listed = String::new();
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        listed = daemon
            .ok("memory.drawers_list", json!({"palace_id": palace}))
            .await
            .to_string();
        if listed.contains("really does persist") {
            break;
        }
    }
    assert!(
        listed.contains("really does persist"),
        "the queued write must reach the palace: {listed}"
    );
    daemon.shutdown().await;
}

/// Why: the tail is what an operator reads instead of SSHing to the box, and
/// the clamp is what stops a request asking for more lines than the ring holds.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_logs_tail_answers_a_bounded_page() {
    let daemon = Daemon::start(test_state()).await;
    let result = daemon.ok("memory.logs_tail", json!({"n": 5})).await;
    assert!(
        result["lines"].is_array(),
        "logs_tail returns lines: {result}"
    );
    assert!(result["total"].is_number());
    daemon.shutdown().await;
}

/// Why: the activity page seeds the console feed on mount, and its filters are
/// caller-supplied. An unreadable `since` must be refused rather than dropped,
/// because a dropped filter returns a correct-looking page filtered by
/// something other than what was asked for.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_activity_refuses_an_unparseable_since() {
    let daemon = Daemon::start(test_state()).await;
    let ok = daemon.ok("memory.activity", json!({})).await;
    assert!(ok["entries"].is_array(), "activity returns entries: {ok}");

    let response = daemon
        .call("memory.activity", json!({"since": "not-a-timestamp"}))
        .await;
    let error = response.error.expect("a bad timestamp must be refused");
    assert_eq!(error.code, trusty_common::uds::server::CODE_INVALID_PARAMS);
    daemon.shutdown().await;
}

/// Why: the dream trio was three separate routes and is now three methods; the
/// aggregate read is the one the console dashboard polls.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_dream_status_answers_an_aggregate() {
    let daemon = Daemon::start(test_state()).await;
    let result = daemon.ok("memory.dream_status", json!({})).await;
    assert!(
        result.is_object(),
        "dream_status returns an object: {result}"
    );
    daemon.shutdown().await;
}

/// Why: the provider probe is what tells the chat panel whether anything is
/// reachable, and it must answer both entries whether or not either upstream is
/// up — a probe that errored when Ollama was absent would read as a broken
/// daemon.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_chat_providers_answers_both_upstreams() {
    let daemon = Daemon::start(test_state()).await;
    let result = daemon.ok("memory.chat_providers", json!({})).await;
    let names: Vec<&str> = result["providers"]
        .as_array()
        .expect("providers is an array")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(names, vec!["ollama", "openrouter"]);
    daemon.shutdown().await;
}

/// Why: the three message endpoints are the SessionStart hook's whole
/// interface, and `mark_read`'s idempotence is what stops two concurrent
/// sessions double-delivering. A send that did not become a listable message
/// would break the hook silently.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_messages_send_list_and_mark_read_round_trip() {
    let state = test_state();
    let inbox = seed_palace(&state, "inbox");
    let daemon = Daemon::start(state).await;

    let sent = daemon
        .ok(
            "memory.message_send",
            json!({
                "to_palace": inbox,
                "purpose": "handoff",
                "content": "the folded message path still delivers",
                "from_palace": "sender",
            }),
        )
        .await;
    assert_eq!(sent["status"], "sent");
    let drawer_id = sent["drawer_id"].as_str().expect("a drawer id").to_string();

    let listed = daemon
        .ok(
            "memory.messages_list",
            json!({"palace": inbox, "unread_only": true}),
        )
        .await;
    assert_eq!(
        listed.as_array().expect("an array").len(),
        1,
        "the sent message must be unread in the inbox: {listed}"
    );

    let first = daemon
        .ok(
            "memory.message_mark_read",
            json!({"palace": inbox, "drawer_id": drawer_id.clone()}),
        )
        .await;
    assert_eq!(first["flipped"], true, "the first ack flips the flag");

    let second = daemon
        .ok(
            "memory.message_mark_read",
            json!({"palace": inbox, "drawer_id": drawer_id}),
        )
        .await;
    assert_eq!(
        second["flipped"], false,
        "a second ack is a success that flipped nothing, not an error"
    );
    daemon.shutdown().await;
}

/// Why (DOC-53 §4.3, the code-critic BLOCK round): the bug this exists to catch
/// is daemon-vs-caller mis-attribution. ONE shared daemon serves every
/// concurrently-attached session, so it must stamp each write with the identity
/// THAT REQUEST carried — never a value derived from the daemon process, which
/// would be identical for every caller and silently collapse two sessions'
/// attribution into one.
///
/// An in-process `dispatch_tool` call cannot show this: it never crosses the
/// shared surface a bridge-mediated caller uses. This used to drive `POST /rpc`
/// for that reason; #6286 makes the socket that surface, so it dials twice with
/// two `tools/call` envelopes carrying different `arguments.workstream` — the
/// exact shape the stdio bridge forwards.
///
/// `force: true` bypasses the rolling near-duplicate gate (#220): without it the
/// two writes, differing only in a marker word, would be similar enough for the
/// SECOND to be skipped — which would make this pass for the wrong reason.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_writes_carry_distinct_ws_tags_per_caller_over_rpc() {
    let state = test_state();
    let palace = seed_palace(&state, "cred-multi-caller");
    let daemon = Daemon::start(state).await;

    for (workstream, marker) in [("ws-alpha", "alpha"), ("ws-beta", "beta")] {
        let answered = daemon
            .ok(
                "tools/call",
                json!({
                    "name": "memory_remember",
                    "arguments": {
                        "palace": palace,
                        "text": format!(
                            "distinct-caller regression content marker {marker} with enough tokens"
                        ),
                        "room": "General",
                        "workstream": workstream,
                        "force": true,
                    }
                }),
            )
            .await;
        // A skipped write would leave one drawer and fail the count below with a
        // misleading message, so the envelope is checked where it is produced.
        let text = answered["content"][0]["text"].as_str().unwrap_or_default();
        let inner: Value = serde_json::from_str(text).unwrap_or_default();
        assert_eq!(
            inner["status"], "stored",
            "expected a stored (not skipped) envelope for {workstream}; got {inner:?}"
        );
    }

    let listed = daemon
        .ok(
            "memory.drawers_list",
            json!({ "palace_id": palace, "limit": 10 }),
        )
        .await;
    let drawers = listed.as_array().expect("drawers array");
    assert_eq!(drawers.len(), 2, "expected two drawers, got {drawers:?}");

    for drawer in drawers {
        let content = drawer["content"].as_str().unwrap_or_default();
        let tags: Vec<&str> = drawer["tags"]
            .as_array()
            .expect("tags array")
            .iter()
            .filter_map(|t| t.as_str())
            .collect();
        let (own, other) = if content.contains("marker alpha") {
            ("ws-alpha", "ws-beta")
        } else if content.contains("marker beta") {
            ("ws-beta", "ws-alpha")
        } else {
            panic!("drawer content did not match either marker: {content:?}");
        };
        assert!(
            tags.contains(&format!("ws:{own}").as_str())
                && tags.contains(&format!("creator:workstream={own}").as_str()),
            "the {own} drawer must carry its own ws tags; got {tags:?}"
        );
        assert!(
            !tags.contains(&format!("ws:{other}").as_str())
                && !tags.contains(&format!("creator:workstream={other}").as_str()),
            "the {own} drawer must NOT leak the {other} caller's ws tags \
             (daemon-vs-caller mis-attribution); got {tags:?}"
        );
    }
    daemon.shutdown().await;
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

/// Why: `memory.chat` is registered with `typed_stream`, and a caller that
/// forgets `"stream": true` must be told so in the one frame it is reading
/// rather than left waiting for a shape it cannot parse. This is the half of
/// the streaming contract that is testable without an LLM.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_chat_refuses_a_unary_call_naming_the_stream_requirement() {
    let daemon = Daemon::start(test_state()).await;
    let response = daemon
        .call("memory.chat", json!({"message": "hello"}))
        .await;
    let error = response
        .error
        .expect("a unary call to a streaming method must be refused");
    assert_eq!(
        error.code,
        trusty_common::uds::server::CODE_STREAM_REQUIRED,
        "the refusal must be the stream-required code, got {}",
        error.message
    );
    daemon.shutdown().await;
}

/// Why: this is the Fail-Open branch the whole streaming extension exists to
/// close. `memory.chat` opens no stream when no provider is configured, and
/// that failure must reach the client as the terminal ERROR frame. The SSE
/// version it replaces wrote `data: {"error": …}` and then ended normally,
/// which a reader could not tell from a completed answer.
///
/// #6315: "no provider is configured" is now pinned by [`test_state`] rather
/// than assumed of the machine. It covers the refusal BEFORE the stream opens —
/// zero items, then the error. The mid-stream half is
/// `rpc_chat_reports_a_midstream_provider_failure_as_the_terminal_error_frame`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_chat_reports_a_provider_failure_as_the_terminal_error_frame() {
    let daemon = Daemon::start(test_state()).await;
    let mut stream = send_framed_stream_request_capped::<_, Value>(
        daemon.socket(),
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "memory.chat",
            "stream": true,
            "params": {"message": "hello"},
        }),
        CALL_TIMEOUT,
        MAX_FRAME_BYTES,
    )
    .await
    .expect("the stream must open even when the handler will fail");

    let first = stream
        .next_frame()
        .await
        .expect("a failed open is a terminal frame, never an empty end");
    let error = first.expect_err("the fixture pinned no chat provider");
    assert!(
        matches!(error, trusty_common::uds::UdsRpcError::Stream { .. }),
        "expected the server's terminal error frame, got {error:?}"
    );
    assert!(
        stream.next_frame().await.is_none(),
        "the failure is reported once, then the stream is done"
    );
    daemon.shutdown().await;
}

/// A `ChatProvider` that streams `deltas`, then fails.
///
/// Why (#6315): the mid-stream failure path — the one the module docs call the
/// Fail-Open branch this extension closed — had no test that did not depend on
/// a real LLM being reachable and slow.
struct FailingChatProvider {
    deltas: Vec<String>,
    error: String,
}

#[async_trait]
impl ChatProvider for FailingChatProvider {
    fn name(&self) -> &str {
        "failing-stub"
    }

    fn model(&self) -> &str {
        "failing-stub"
    }

    async fn chat_stream(
        &self,
        _messages: Vec<ChatMessage>,
        _tools: Vec<ToolDef>,
        tx: Sender<ChatEvent>,
    ) -> anyhow::Result<()> {
        for delta in &self.deltas {
            let _ = tx.send(ChatEvent::Delta(delta.clone())).await;
        }
        let _ = tx.send(ChatEvent::Error(self.error.clone())).await;
        Ok(())
    }
}

/// Why (#6315): a provider that fails AFTER emitting tokens is the case a
/// reader cannot diagnose on its own — the items look like a normal answer, so
/// only the frame the stream ENDS on says whether it finished or was cut off.
/// The pre-open refusal above never reaches this path, and until the provider
/// was pinned nothing could drive it without a real upstream.
/// What: pins a stub that streams one delta and then errors, and asserts the
/// delta arrives as an item, the failure as the terminal error frame, and
/// nothing after it.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_chat_reports_a_midstream_provider_failure_as_the_terminal_error_frame() {
    let provider = Arc::new(FailingChatProvider {
        deltas: vec!["partial ".to_string()],
        error: "upstream refused mid-stream".to_string(),
    }) as Arc<dyn ChatProvider>;
    let daemon = Daemon::start(test_state_with_chat_provider(Some(provider))).await;

    let mut stream = send_framed_stream_request_capped::<_, Value>(
        daemon.socket(),
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "memory.chat",
            "stream": true,
            "params": {"message": "hello"},
        }),
        CALL_TIMEOUT,
        MAX_FRAME_BYTES,
    )
    .await
    .expect("the stream opens — this provider fails after it is open");

    let item = stream
        .next_frame()
        .await
        .expect("the delta the stub produced before failing")
        .expect("a delta is an item, not the terminal error");
    assert_eq!(
        item["delta"], "partial ",
        "the token frame must carry the delta verbatim, got {item}"
    );

    let error = stream
        .next_frame()
        .await
        .expect("a mid-stream failure ends the stream with an error, never cleanly")
        .expect_err("the stub failed, so this frame is the failure");
    match error {
        trusty_common::uds::UdsRpcError::Stream { ref error, .. } => assert!(
            error.message.contains("upstream refused mid-stream"),
            "the terminal frame must carry the provider's own reason, got {}",
            error.message
        ),
        other => panic!("expected the server's terminal error frame, got {other:?}"),
    }

    assert!(
        stream.next_frame().await.is_none(),
        "the failure is reported once, then the stream is done"
    );
    daemon.shutdown().await;
}

/// Why (#6286): `memory.activity_stream` is what `/sse` was, and the whole
/// point is that a reader learns of an event WITHOUT asking. A test that polled
/// would pass against the 2-second `memory.activity` tick this replaces and
/// prove nothing.
/// What: opens the stream, then triggers an event through a separate call, and
/// asserts the frame arrives on the already-open stream with the same
/// `type`-tagged body the SSE `data:` lines carried.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_activity_stream_delivers_an_event_without_polling() {
    let state = test_state();
    let palace = seed_palace(&state, "stream-palace");
    let daemon = Daemon::start(state).await;

    let mut stream = send_framed_stream_request_capped::<_, Value>(
        daemon.socket(),
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "memory.activity_stream",
            "stream": true,
        }),
        CALL_TIMEOUT,
        MAX_FRAME_BYTES,
    )
    .await
    .expect("the stream opens");

    // A second connection, so the event is genuinely pushed onto the first
    // rather than being a reply to anything it sent.
    daemon
        .ok(
            "memory.drawer_create",
            json!({
                "palace_id": palace,
                "content": "an event the stream has to carry",
                "force": true,
            }),
        )
        .await;

    let frame = tokio::time::timeout(CALL_TIMEOUT, stream.next_frame())
        .await
        .expect("an emitted event must reach an open stream promptly")
        .expect("the stream carries the event rather than ending")
        .expect("the frame is an item, not a terminal error");
    assert_eq!(
        frame["type"], "drawer_added",
        "the frame body is the `type`-tagged DaemonEvent: {frame}"
    );
    assert_eq!(frame["palace_id"], palace.as_str());

    daemon.shutdown().await;
}

/// Why (#6286): `/sse` began at the subscription and this does too, which is a
/// contract a reader has to be able to rely on. A stream that replayed history
/// would make the monitor's log show the whole activity table every time the
/// TUI opened; one that a reader WRONGLY assumes replays shows an empty pane
/// and reads as an idle daemon. Either way the answer has to be pinned.
/// What: emits an event BEFORE opening the stream, then opens it and asserts
/// nothing arrives — while a later event does.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_activity_stream_does_not_replay_history() {
    let state = test_state();
    let palace = seed_palace(&state, "replay-palace");
    let daemon = Daemon::start(state).await;

    daemon
        .ok(
            "memory.drawer_create",
            json!({
                "palace_id": palace,
                "content": "an event from before the stream opened",
                "force": true,
            }),
        )
        .await;

    let mut stream = send_framed_stream_request_capped::<_, Value>(
        daemon.socket(),
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "memory.activity_stream",
            "stream": true,
        }),
        CALL_TIMEOUT,
        MAX_FRAME_BYTES,
    )
    .await
    .expect("the stream opens");

    // Nothing to read: the prior event is history, and history is what
    // `memory.activity` is for.
    let quiet = tokio::time::timeout(Duration::from_millis(300), stream.next_frame()).await;
    assert!(
        quiet.is_err(),
        "a freshly opened stream must not replay: {quiet:?}"
    );

    // And the stream is live rather than merely silent.
    daemon
        .ok(
            "memory.drawer_create",
            json!({
                "palace_id": palace,
                "content": "an event from after the stream opened",
                "force": true,
            }),
        )
        .await;
    let frame = tokio::time::timeout(CALL_TIMEOUT, stream.next_frame())
        .await
        .expect("a later event still arrives")
        .expect("the stream is open")
        .expect("the frame is an item");
    assert_eq!(frame["type"], "drawer_added");

    daemon.shutdown().await;
}

// ---------------------------------------------------------------------------
// The socket itself
// ---------------------------------------------------------------------------

/// Why: trusty-memory is the multi-client case ADR-0031/ADR-0032 cite as the
/// reason a resident daemon exists — many stdio bridges forward through one
/// process. An accept loop that served inline would be read as dead under
/// exactly the load it was handling, because a saturated accept queue answers
/// ECONNREFUSED on macOS.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_serves_concurrent_connections() {
    const CLIENTS: usize = 24;
    let daemon = Daemon::start(test_state()).await;
    let socket = daemon.socket().to_path_buf();

    let calls = (0..CLIENTS).map(|i| {
        let socket = socket.clone();
        tokio::spawn(async move {
            send_framed_request_capped::<_, RpcResponse>(
                &socket,
                &frame(i as i64, "memory.status", json!({})),
                CALL_TIMEOUT,
                MAX_FRAME_BYTES,
            )
            .await
        })
    });

    let answers = futures::future::join_all(calls).await;
    for (i, answer) in answers.into_iter().enumerate() {
        let response = answer
            .unwrap_or_else(|e| panic!("client {i} task panicked: {e}"))
            .unwrap_or_else(|e| panic!("client {i} call failed: {e}"));
        assert!(
            response.result.is_some(),
            "client {i} got an error: {:?}",
            response.error
        );
        assert_eq!(response.id, json!(i as i64), "ids must not cross wires");
    }
    daemon.shutdown().await;
}

/// Why: a frame past the shared 8 MiB default must be ACCEPTED, because this
/// service raises its own budget to 32 MiB and a request that the client sends
/// happily and the server refuses is the failure mode the two matching figures
/// exist to prevent.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_accepts_a_request_larger_than_the_shared_default() {
    let daemon = Daemon::start(test_state()).await;
    // 12 MiB of padding: past `trusty_common::uds::MAX_FRAME_BYTES` (8 MiB),
    // inside this service's 32 MiB. `memory.status` ignores its params, so what
    // is under test is the read, not the handler.
    let padding = "x".repeat(12 * 1024 * 1024);
    let response = send_framed_request_capped::<_, RpcResponse>(
        daemon.socket(),
        &frame(1, "memory.status", json!({"pad": padding})),
        CALL_TIMEOUT,
        MAX_FRAME_BYTES,
    )
    .await
    .expect("a 12 MiB frame is inside this service's budget");
    assert!(response.result.is_some(), "{:?}", response.error);
    daemon.shutdown().await;
}

/// Why: 32 MiB is a bound, not the absence of one. A frame past it must be
/// REFUSED rather than buffered, and the refusal must not take the accept loop
/// down with it — a peer that floods the socket would otherwise be a way to
/// stop the daemon answering anyone.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_refuses_a_request_past_its_own_budget() {
    let daemon = Daemon::start(test_state()).await;

    // One byte past the budget, so what is under test is the boundary rather
    // than a wildly oversized payload.
    let padding = "x".repeat(MAX_FRAME_BYTES as usize);
    let refused = send_framed_request_capped::<_, RpcResponse>(
        daemon.socket(),
        &frame(1, "memory.status", json!({"pad": padding})),
        CALL_TIMEOUT,
        // The client's own budget is raised past the server's so the refusal
        // under test is the SERVER's. With both at 32 MiB the client would
        // refuse to write and the server would never see the frame.
        MAX_FRAME_BYTES * 2,
    )
    .await;
    assert!(
        refused.is_err(),
        "a frame past the server's budget must not be answered"
    );

    // The loop is still serving: this is the half that matters, because a
    // refusal that killed the accept loop would look identical on the first
    // request.
    let after = daemon.ok("memory.status", json!({})).await;
    assert!(
        after["version"].is_string(),
        "the accept loop must survive an oversized frame: {after}"
    );
    daemon.shutdown().await;
}

/// Why: `bind_hardened` and `UnixListener`'s `Drop` both leave the socket file
/// behind, so a server that just returned would leave a path the next start
/// fails to bind. The unlink is what stops that, and a test that deleted the
/// file itself would pass whether or not the unlink existed — which is why this
/// drives the real shutdown path.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_unlinks_its_socket_on_shutdown() {
    let daemon = Daemon::start(test_state()).await;
    let socket = daemon.socket().to_path_buf();
    assert!(socket.exists(), "the socket must exist while serving");
    daemon.shutdown().await;
    assert!(
        !socket.exists(),
        "the socket file must be unlinked on shutdown: {}",
        socket.display()
    );
}

/// Why: the path is derived rather than published, so every consumer computes
/// the same one. A name that drifted would leave each side dialling its own.
/// Test: itself.
#[test]
fn socket_path_is_named_for_this_daemon() {
    // #5937: resolves the data dir, which sibling tests redirect.
    let _env = crate::commands::env_test_lock().blocking_lock();
    let path = socket_path().expect("the data directory must resolve");
    assert!(
        path.ends_with("trusty-memory.sock"),
        "unexpected socket path: {}",
        path.display()
    );
}

/// Why: `remove_retired_discovery_files` resolves the real `$HOME`, so it is
/// never driven from a test. Its removal helper is, against a temp path — an
/// absent file must be tolerated because that is the fresh-install case.
/// Test: itself.
#[test]
fn remove_if_present_deletes_a_stale_file_and_tolerates_an_absent_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stale = tmp.path().join("http_addr");
    std::fs::write(&stale, "127.0.0.1:7070\n").expect("write");
    super::remove_if_present(&stale);
    assert!(!stale.exists(), "a stale discovery file must be removed");
    // Second call: the file is gone and this must not panic or log an error.
    super::remove_if_present(&stale);
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Create a real palace on disk and return its id.
fn seed_palace(state: &AppState, name: &str) -> String {
    use crate::engine::palace::{Palace, PalaceId};
    let id = PalaceId::new(name);
    let palace = Palace {
        id: id.clone(),
        name: name.to_string(),
        description: None,
        created_at: chrono::Utc::now(),
        data_dir: state.data_root.join(name),
    };
    state
        .registry
        .create_palace(&state.data_root, palace)
        .expect("create the test palace");
    id.0
}

/// Why (#6601 review): the reserve was documented as bounding this flush and
/// nothing enforced it — `bm25_lane::shutdown` holds the residency mutex and
/// flushes every resident palace with no deadline. An unbounded flush spends the
/// whole reserve, so `serve_with_shutdown` never reaches its socket unlink and
/// the SIGKILL leaves the stale socket file behind.
///
/// What: a flush that never completes must be abandoned at the budget, and the
/// wait must be the budget rather than the flush.
/// Test: this test itself.
#[tokio::test]
async fn an_exit_flush_that_overruns_the_reserve_is_abandoned() {
    let budget = std::time::Duration::from_millis(120);
    let started = std::time::Instant::now();

    let completed = super::flush_within_reserve(std::future::pending::<()>(), budget).await;

    assert!(!completed, "a flush that never finishes must report as cut");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= budget,
        "the flush must get its whole budget, not less: {elapsed:?}"
    );
    assert!(
        elapsed < budget * 8,
        "an overrunning flush must not hold the exit path open: {elapsed:?}"
    );
}

/// Why (#6601 review): the bound must not become a delay. A flush that finishes
/// promptly — the normal case, and the only one on a small palace set — has to
/// return as soon as it is done, or every clean shutdown pays the reserve.
/// What: a flush that completes immediately returns immediately and reports
/// completion.
/// Test: this test itself.
#[tokio::test]
async fn a_prompt_exit_flush_is_not_cut_short() {
    let budget = std::time::Duration::from_secs(30);
    let started = std::time::Instant::now();

    let completed = super::flush_within_reserve(async {}, budget).await;

    assert!(completed, "a flush that finished must report as finished");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the bound must not delay a flush that already returned"
    );
}

/// Create a real palace on disk WITHOUT registering it in `state`'s registry.
///
/// Why: `create_palace` registers the handle it opened, and `open_palace`
/// returns a resident handle without touching disk — so a palace seeded the
/// usual way opens no matter what its files look like. A separate registry
/// instance writes the same bytes and leaves `state.registry` cold, which is
/// the only way to exercise an open that fails.
fn seed_palace_off_registry(state: &AppState, name: &str) -> String {
    use crate::engine::PalaceRegistry;
    use crate::engine::palace::{Palace, PalaceId};
    let id = PalaceId::new(name);
    let palace = Palace {
        id: id.clone(),
        name: name.to_string(),
        description: None,
        created_at: chrono::Utc::now(),
        data_dir: state.data_root.join(name),
    };
    PalaceRegistry::new()
        .create_palace(&state.data_root, palace)
        .expect("create the test palace off-registry");
    id.0
}

// ---------------------------------------------------------------------------
// #14954: a recall whose client hangs up opens no widen; a write still lands
// ---------------------------------------------------------------------------

/// The session the scope gate would tag a Bound caller's recall with.
const HANGUP_SESSION: &str = "sess-hangup";

/// How long the test gives the server to see a hang-up before it releases the
/// held open. The server polls for a closed peer every 50 ms
/// (`trusty_common::uds::server::hangup`); this is a bound on that poll, not
/// an ordering: the in-flight point is proven by [`until_open_started`].
const HANGUP_GRACE: Duration = Duration::from_millis(500);

/// How long a negative check watches for the widen to open once the released
/// recall could have finished (the palace is resident by then).
const SETTLE_BOUND: Duration = Duration::from_secs(2);

/// A state whose palace `name` is on disk and not resident, with a long
/// recall open wait, so a held open keeps a call in flight (the gate waits at
/// most its 3 s exchange-safe bound).
fn held_open_state(name: &str) -> (AppState, crate::engine::palace::PalaceId) {
    let state = test_state().with_recall_limits(crate::service::op_limits::RecallLimits {
        open_wait: Duration::from_secs(10),
        all_deadline: Duration::from_secs(20),
    });
    let id = crate::engine::palace::PalaceId::new(seed_palace_off_registry(&state, name));
    (state, id)
}

/// A Bound-style `tools/call` frame: `tool` with `arguments`, newline-ended.
fn tool_call_bytes(tool: &str, arguments: Value) -> Vec<u8> {
    let request = frame(
        1,
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    );
    let mut bytes = serde_json::to_vec(&request).expect("encode frame");
    bytes.push(b'\n');
    bytes
}

/// The `arguments` of a tagged recall of `palace`, as the gate leaves them.
fn tagged_recall(palace: &str) -> Value {
    json!({
        "palace": palace,
        "query": "nothing is stored here",
        crate::scope::SCOPE_SESSION_ARG: HANGUP_SESSION,
    })
}

/// Wait, bounded, until a call has joined the held open: it is mid-flight.
async fn until_open_started(state: &AppState) {
    let bound = tokio::time::Instant::now() + CALL_TIMEOUT;
    while state.recall_opens.opens_started() == 0 {
        assert!(
            tokio::time::Instant::now() < bound,
            "the call never reached the palace open"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Wait, bounded, until the registry holds `id` (the held open finished).
async fn until_resident(state: &AppState, id: &crate::engine::palace::PalaceId) {
    let bound = tokio::time::Instant::now() + CALL_TIMEOUT;
    while state.registry.peek(id).is_none() {
        assert!(
            tokio::time::Instant::now() < bound,
            "the open never registered {id:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Send `bytes` on a fresh connection, wait until the call is mid-flight,
/// then hang up fully (both halves) before the answer is written.
async fn send_then_hang_up(daemon: &Daemon, state: &AppState, bytes: &[u8]) {
    use tokio::io::AsyncWriteExt;
    let mut client = tokio::net::UnixStream::connect(daemon.socket())
        .await
        .expect("dial the daemon");
    client.write_all(bytes).await.expect("write the frame");
    client.flush().await.expect("flush the frame");
    until_open_started(state).await;
    drop(client);
    tokio::time::sleep(HANGUP_GRACE).await;
}

/// Why (#14954): a Bound caller's recall whose client hangs up mid-flight has
/// no caller left to read its miss, so that miss must never open the widen.
/// What: holds the palace open so a tagged `tools/call` `memory_recall` is in
/// flight, drops the client socket, releases the open, and then watches the
/// widen for [`SETTLE_BOUND`]: it must stay closed.
/// Catches: the server running a recall to completion after its client is
/// gone (no cancel-on-hangup for a `tools/call` recall), so the miss counts.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)] // #14954: holding the open lock is the point
async fn rpc_a_tools_call_recall_whose_client_hangs_up_opens_no_widen_14954() {
    let (state, id) = held_open_state("hangup-recall");
    let daemon = Daemon::start(state.clone()).await;
    let lock = state.registry.open_lock_for_test(&id);
    let held = lock.lock();
    let bytes = tool_call_bytes("memory_recall", tagged_recall("hangup-recall"));
    send_then_hang_up(&daemon, &state, &bytes).await;
    drop(held);
    until_resident(&state, &id).await;

    let settle = tokio::time::Instant::now() + SETTLE_BOUND;
    while tokio::time::Instant::now() < settle {
        assert!(
            !state.scope.sequence.may_widen(HANGUP_SESSION),
            "the abandoned recall's miss opened the widen"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    daemon.shutdown().await;
}

/// Why (#14954): the control. The same held recall, with the client still
/// connected, delivers its miss, and that miss opens the widen.
/// Catches: a fix that cancels or discards a recall whose client waits.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)] // #14954: holding the open lock is the point
async fn rpc_a_tools_call_recall_whose_client_waits_opens_the_widen_14954() {
    let (state, id) = held_open_state("connected-recall");
    let daemon = Daemon::start(state.clone()).await;
    let lock = state.registry.open_lock_for_test(&id);
    let held = lock.lock();
    let socket = daemon.socket().to_path_buf();
    let request = frame(
        1,
        "tools/call",
        json!({ "name": "memory_recall", "arguments": tagged_recall("connected-recall") }),
    );
    let call = tokio::spawn(async move {
        send_framed_request_capped(&socket, &request, CALL_TIMEOUT, MAX_FRAME_BYTES).await
    });
    until_open_started(&state).await;
    drop(held);
    let response = call
        .await
        .expect("the call task")
        .expect("the connected recall answers");
    assert!(response.error.is_none(), "{:?}", response.error);
    assert!(
        state.scope.sequence.may_widen(HANGUP_SESSION),
        "a delivered miss opens the widen"
    );
    daemon.shutdown().await;
}

/// Why (#14954): cancel-on-hangup must never reach a write. A `tools/call`
/// `memory_remember` whose client hangs up mid-flight still stores its drawer.
/// What: holds the palace open so the write is in flight, drops the client,
/// releases the open, and waits, bounded, for the drawer to appear.
/// Catches: a cancel marker matched on `tools/call` alone, which would drop
/// every write sent in that envelope.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)] // #14954: holding the open lock is the point
async fn rpc_a_tools_call_write_whose_client_hangs_up_still_completes_14954() {
    let (state, id) = held_open_state("hangup-write");
    let daemon = Daemon::start(state.clone()).await;
    let lock = state.registry.open_lock_for_test(&id);
    let held = lock.lock();
    let bytes = tool_call_bytes(
        "memory_remember",
        json!({
            "palace": "hangup-write",
            "text": "A write whose client hung up is still applied",
            "room": "General",
        }),
    );
    send_then_hang_up(&daemon, &state, &bytes).await;
    drop(held);
    until_resident(&state, &id).await;

    let bound = tokio::time::Instant::now() + CALL_TIMEOUT;
    loop {
        let listed = crate::tools::dispatch_tool(
            &state,
            "memory_list",
            json!({ "palace": "hangup-write", "limit": 50 }),
        )
        .await
        .expect("memory_list");
        if listed["drawers"].as_array().is_some_and(|d| d.len() == 1) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < bound,
            "the write was not applied: {listed}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    daemon.shutdown().await;
}
