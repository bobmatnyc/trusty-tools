//! Tests for `TrustyMemoryClient` (issue #3225).
//!
//! Why: split out of `mod.rs` to keep the production file under the 500-SLOC
//! cap (mirrors the `redb_usearch/{mod,tests}.rs` split already established in
//! this crate).
//! What: unit tests for `ns_id`/health-check, the daemon-down error path
//! (#13059: no embedded fallback), plus a mock-daemon round-trip proving
//! insert/get/delete/search against the real method names. The mock serves a
//! real Unix socket since #6286 — the REST routes it used to mount no longer
//! exist.
//! Test: this *is* the test module.

use super::*;
use crate::uds_mock::{self, MockMemoryDaemon, RpcError};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

/// A socket path nothing can be serving.
///
/// Why (#6286): the retired rigs pointed at `127.0.0.1:19999` — a port assumed
/// unused — so a dial failed immediately rather than timing out. A path under a
/// directory that cannot exist is the socket equivalent, and unlike a port it
/// cannot be taken by something else on the machine.
fn unreachable_socket() -> &'static Path {
    Path::new("/nonexistent/trusty-memory/trusty-memory.sock")
}

/// Why: If the daemon is not running we must report unreachable rather
/// than block startup. Pointing at a socket nothing serves is the simplest way
/// to verify that without spinning up real infra.
/// What: Build a client on an absent socket and call `health_check`; assert
/// false.
/// Test: This test.
#[tokio::test]
async fn health_check_false_when_daemon_absent() {
    let client = TrustyMemoryClient::new(unreachable_socket());
    assert!(!client.health_check().await);
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(d) = pending.pop() {
        for entry in std::fs::read_dir(&d).expect("read test dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// Why (#13059): with the daemon down, the old `MemoryBackend::auto_detect`
/// fell back to an embedded redb + usearch store, so a write landed where the
/// assistant's palace never sees it. Memory must now stop with a clear error.
/// What: a client on a socket path inside a tempdir that nothing serves; a
/// write and a read each return [`TrustyMemoryError::Unavailable`] naming
/// trusty-memory (not `Ok(None)`), and no file — redb, usearch or otherwise —
/// appears under the tempdir, which is where the old fallback's store lived in
/// these tests.
/// Test: This test.
#[tokio::test]
async fn write_and_read_fail_with_unavailable_when_daemon_down() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("trusty-memory.sock");
    let client = TrustyMemoryClient::new(socket.clone());

    let err = client
        .insert(Segment::Brief, "k", &[0.0; 4], json!({ "fact": "x" }))
        .await
        .expect_err("a write with the daemon down must fail");
    assert!(
        matches!(
            err.downcast_ref::<TrustyMemoryError>(),
            Some(TrustyMemoryError::Unavailable { socket: s, .. }) if *s == socket
        ),
        "got: {err:#}"
    );
    assert!(
        err.to_string().contains("trusty-memory is unavailable"),
        "the outermost message must name trusty-memory; got: {err}"
    );

    let err = client
        .get(Segment::Brief, "k")
        .await
        .expect_err("a read with the daemon down must fail, not answer None");
    assert!(err.is::<TrustyMemoryError>(), "got: {err:#}");

    let created = files_under(dir.path());
    assert!(
        created.is_empty(),
        "no store file may be created: {created:?}"
    );
}

/// Why (issue #3336, then #6286): this defaulted to a hard-coded `7775` that
/// had drifted from the daemon's real bind port, so auto-detection probed a
/// port nothing listens on and every install fell back to the embedded store.
/// The fix pinned it to `trusty_memory::DEFAULT_HTTP_PORT`; ADR-0032 removed
/// both the port and the constant, and the path is now derived — so there is no
/// literal left to drift. What can still go wrong is the client and the daemon
/// deriving DIFFERENT paths, which this pins by asserting the client's answer
/// against `trusty_memory::socket_path`, the daemon's own call.
///
/// #7994: both calls derive their answer from `$HOME`, and `mcp::config`'s
/// tests swap `$HOME` under `test_env::HOME_LOCK`. Reading it twice without
/// that lock lets a swap land BETWEEN the two reads, so the assertion compares
/// two different homes and fails for a reason the derivation never had.
/// Test: This test.
#[test]
fn default_trusty_socket_is_the_derived_daemon_path() {
    let _home = crate::test_env::HOME_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let expected = trusty_memory::socket_path().expect("the daemon resolves its own socket");
    assert_eq!(default_trusty_socket(), expected);
}

/// Why: `ns_id` is what keeps separate segments from colliding in the
/// daemon's flat key namespace. Lock the format with a test so refactors
/// don't silently break cross-segment isolation.
/// What: Build ns ids for two different segments + same logical id;
/// assert they differ and contain the segment prefix.
/// Test: This test.
#[test]
fn ns_id_namespaces_by_segment() {
    let a = TrustyMemoryClient::ns_id(Segment::Brief, "abc");
    let b = TrustyMemoryClient::ns_id(Segment::History, "abc");
    assert_ne!(a, b);
    assert!(a.contains(Segment::Brief.prefix()));
    assert!(b.contains(Segment::History.prefix()));
}

/// #7443: the daemon's palace namespace is shared by every process that dials
/// it, so two assistants using the native memory tools would address one
/// `trusty-agents-mem` palace unless the client carries a scope.
///
/// Why: `ns_id` above namespaces by SEGMENT, which is a content-type, not a
/// tenant — it cannot separate two assistants writing the same segment.
/// What: two scoped clients and one unscoped one; asserts all three address
/// different palaces for the same segment, and that the unscoped id keeps its
/// pre-#7443 spelling.
/// Test: This test.
#[test]
fn scoped_clients_address_scoped_palaces() {
    let alpha = TrustyMemoryClient::new_for_assistant(
        unreachable_socket(),
        crate::memory::MemoryScope::new("alpha").expect("alpha"),
    );
    let beta = TrustyMemoryClient::new_for_assistant(
        unreachable_socket(),
        crate::memory::MemoryScope::new("beta").expect("beta"),
    );
    let unscoped = TrustyMemoryClient::new(unreachable_socket());
    assert_eq!(
        alpha.palace_id_for(Segment::AgentMemory),
        "trusty-agents-alpha-mem"
    );
    assert_ne!(
        alpha.palace_id_for(Segment::AgentMemory),
        beta.palace_id_for(Segment::AgentMemory),
        "two assistants must not address one AgentMemory palace"
    );
    assert_eq!(
        unscoped.palace_id_for(Segment::AgentMemory),
        "trusty-agents-mem",
        "an unscoped client must keep addressing its existing palace"
    );
}

/// Why: `search` must fail loudly and descriptively rather than
/// silently return an empty/wrong result — see the method's doc comment
/// for the architectural reason a vector query can't reach
/// trusty-memory's text-only recall endpoint.
/// What: Call `search` on a client pointed at an absent socket (the error must
/// come from the "not supported" short-circuit, not a transport failure — this
/// must be true even with zero I/O).
/// Test: This test.
#[tokio::test]
async fn search_returns_descriptive_unsupported_error() {
    let client = TrustyMemoryClient::new(unreachable_socket());
    let err = client
        .search(Segment::AgentMemory, &[0.0_f32; 4], 5)
        .await
        .expect_err("search must be rejected, not silently succeed");
    assert!(
        err.to_string().contains("not supported"),
        "unexpected error message: {err}"
    );
}

// -----------------------------------------------------------------
// Mock daemon mirroring trusty-memory's REAL method names.
//
// Why: `trusty-assistants` cannot take a dev-dependency on `trusty-memory` without
// an awkward cross-crate coupling for a single test module (pulling in the
// whole daemon crate and its ONNX embedder just to prove five methods and their
// DTO shapes are wired correctly is disproportionate). Before #6286 this served
// trusty-memory's five REST routes with axum; those routes are gone, so it
// serves the five methods that replaced them over the same framed socket the
// real daemon binds: `memory.health`, `palace_create`, `memory.drawer_create`,
// `memory.drawers_list` and `memory.drawer_delete`.
// What: An in-memory drawer store keyed by tag, guarded by a
// `std::sync::Mutex`, mounted as the mock router's catch-all.
// -----------------------------------------------------------------

use std::sync::Mutex as StdMutex;

#[derive(Clone)]
struct MockDrawer {
    id: Uuid,
    content: String,
    tags: Vec<String>,
    /// Captured `force` flag from the create request — lets tests assert the
    /// client actually sent `force: true` (issue #3225 finding 2: the real
    /// daemon's quality gate rejects JSON-shaped `content` without it).
    force: bool,
}

#[derive(Default)]
struct MockState {
    drawers: StdMutex<Vec<MockDrawer>>,
}

async fn spawn_mock_server() -> (MockMemoryDaemon, Arc<MockState>) {
    let state = Arc::new(MockState::default());
    let served = Arc::clone(&state);

    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let state = Arc::clone(&served);
        let method = method.to_string();
        Box::pin(async move {
            match method.as_str() {
                "memory.health" => Ok(json!({"status": "ok"})),
                "palace_create" => Ok(json!({"id": params["name"].clone()})),
                "memory.drawer_create" => {
                    let id = Uuid::new_v4();
                    state.drawers.lock().unwrap().push(MockDrawer {
                        id,
                        content: params["content"].as_str().unwrap_or_default().to_string(),
                        tags: params["tags"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        force: params["force"].as_bool().unwrap_or(false),
                    });
                    Ok(json!({"id": id}))
                }
                "memory.drawers_list" => {
                    let wanted = params["tag"].as_str().map(str::to_string);
                    let drawers = state.drawers.lock().unwrap();
                    let rows: Vec<Value> = drawers
                        .iter()
                        .filter(|d| match &wanted {
                            Some(t) => d.tags.iter().any(|x| x == t),
                            None => true,
                        })
                        .map(|d| json!({"id": d.id, "content": d.content, "tags": d.tags}))
                        .collect();
                    Ok(Value::Array(rows))
                }
                "memory.drawer_delete" => {
                    let wanted = params["drawer_id"].as_str().unwrap_or_default().to_string();
                    state
                        .drawers
                        .lock()
                        .unwrap()
                        .retain(|d| d.id.to_string() != wanted);
                    Ok(json!({"deleted": true}))
                }
                other => Err(RpcError::method_not_found(other, &[])),
            }
        })
    })
    .await;

    (daemon, state)
}

/// Why: the core regression test for issue #3225 — proves the health probe
/// reaches the daemon when it answers `memory.health` on its socket. #13059
/// turned it from an `auto_detect` backend-selection test into a probe test.
/// What: Spin the mock daemon and assert `health_check` is true.
/// Test: This test.
#[tokio::test]
async fn health_check_true_when_daemon_reachable() {
    let (daemon, _state) = spawn_mock_server().await;
    let client = TrustyMemoryClient::new(daemon.socket());
    assert!(client.health_check().await);
}

/// Why: proves the full insert -> get -> delete round trip hits the
/// real route paths (`POST /api/v1/palaces`,
/// `POST/GET /api/v1/palaces/{id}/drawers`,
/// `DELETE /api/v1/palaces/{id}/drawers/{uuid}`) with correctly-shaped
/// bodies, and that `get` losslessly recovers the original payload.
/// What: insert a JSON payload, `get` it back and assert equality,
/// delete it, then assert `get` returns `None`.
/// Test: This test.
#[tokio::test]
async fn insert_get_delete_round_trip_against_mock_daemon() {
    let (daemon, _state) = spawn_mock_server().await;
    let client = TrustyMemoryClient::new(daemon.socket());

    let payload = json!({"text": "the quokka is a marsupial", "n": 7});
    client
        .insert(Segment::Brief, "rec-1", &[0.1, 0.2, 0.3], payload.clone())
        .await
        .expect("insert should succeed");

    let got = client
        .get(Segment::Brief, "rec-1")
        .await
        .expect("get should succeed");
    assert_eq!(got, Some(payload));

    client
        .delete(Segment::Brief, "rec-1")
        .await
        .expect("delete should succeed");
    let after = client
        .get(Segment::Brief, "rec-1")
        .await
        .expect("get after delete should succeed");
    assert!(after.is_none());
}

/// Why: repeated `insert` calls for the same id must overwrite, not
/// accumulate — the local redb-backed store is upsert-keyed and callers
/// (e.g. a future recall path) should not see stale duplicates.
/// What: insert twice with different payloads under the same id; assert
/// only the second payload is visible via `get`.
/// Test: This test.
#[tokio::test]
async fn insert_upserts_existing_id() {
    let (daemon, _state) = spawn_mock_server().await;
    let client = TrustyMemoryClient::new(daemon.socket());

    client
        .insert(Segment::Brief, "rec-1", &[0.0], json!({"v": 1}))
        .await
        .unwrap();
    client
        .insert(Segment::Brief, "rec-1", &[0.0], json!({"v": 2}))
        .await
        .unwrap();

    let got = client.get(Segment::Brief, "rec-1").await.unwrap();
    assert_eq!(got, Some(json!({"v": 2})));
}

/// Why: issue #3225 finding 2 — the REAL trusty-memory daemon runs a
/// signal/noise quality gate on `content` that rejects JSON-shaped payloads
/// by design (`non_alphabetic_ratio` — see
/// `crates/trusty-memory/src/service/core.rs`'s `create_drawer` doc comment
/// and its `create_drawer_rejects_json_content_without_force` /
/// `create_drawer_force_bypasses_quality_gate_for_json_content` daemon-side
/// tests). `insert_get_delete_round_trip_against_mock_daemon` above passed
/// even before `force` existed only because its payload happened to embed
/// an English sentence (`"the quokka is a marsupial"`), which would NOT
/// reproduce a rejection against the real daemon. This test uses a
/// realistic low-prose payload — the shape `TrustyMemoryClient` actually
/// needs to support (scores, ids, small structured records) — and proves
/// the client always sets `force: true` on the wire, not just that the
/// (gate-less) mock round-trips successfully.
/// What: inserts `{"score":0.42,"id":"a1b2","tier":3}`, then inspects the
/// mock server's captured request directly and asserts `force == true`.
/// Test: this test.
#[tokio::test]
async fn insert_sends_force_true_for_realistic_low_prose_payload() {
    let (daemon, state) = spawn_mock_server().await;
    let client = TrustyMemoryClient::new(daemon.socket());

    let payload = json!({"score": 0.42, "id": "a1b2", "tier": 3});
    client
        .insert(Segment::Brief, "rec-1", &[0.0], payload.clone())
        .await
        .expect("insert should succeed even for a low-prose JSON payload");

    let drawers = state.drawers.lock().unwrap();
    assert_eq!(drawers.len(), 1, "expected exactly one drawer");
    assert!(
        drawers[0].force,
        "TrustyMemoryClient::insert must set force:true so the real daemon's \
         quality gate does not reject JSON-shaped content"
    );
    let got: Value = serde_json::from_str(&drawers[0].content).unwrap();
    assert_eq!(got, payload);
}

/// Why: `get`/`delete` must behave correctly when nothing matches the
/// requested id instead of erroring.
/// What: `get` on a never-inserted id returns `None`; `delete` on it is
/// a silent no-op success.
/// Test: This test.
#[tokio::test]
async fn get_and_delete_are_clean_when_absent() {
    let (daemon, _state) = spawn_mock_server().await;
    let client = TrustyMemoryClient::new(daemon.socket());

    assert_eq!(client.get(Segment::Brief, "missing").await.unwrap(), None);
    client.delete(Segment::Brief, "missing").await.unwrap();
}

/// Why (#9538): the memory client must refuse a daemon from another protocol
/// release by name, not proceed and misparse its replies.
/// What: a daemon reporting a protocol past the supported range; `get` fails
/// with the protocol refusal and sends no application call.
/// Test: this test.
#[tokio::test]
async fn client_refuses_a_daemon_with_an_unsupported_protocol() {
    let beyond = *trusty_common::memory_rpc::SUPPORTED_MEMORY_PROTOCOLS.end() + 1;
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    let daemon = uds_mock::spawn_with_protocol(beyond, move |_m: &str, _p: Value| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(json!({})) })
    })
    .await;
    let client = TrustyMemoryClient::new(daemon.socket());

    let err = client
        .get(Segment::Context, "k")
        .await
        .expect_err("an incompatible daemon must be refused");

    assert!(
        format!("{err:#}").contains("unsupported trusty-memory protocol"),
        "got: {err:#}"
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// Why (#9538): an unsupported-protocol daemon looked identical to a down one.
/// What: `probe_health` surfaces the named refusal, not
/// [`TrustyMemoryError::Unavailable`] (#13059: the daemon answered), and
/// `health_check` reads false.
/// Test: this test.
#[tokio::test]
async fn health_check_names_an_unsupported_protocol() {
    let beyond = *trusty_common::memory_rpc::SUPPORTED_MEMORY_PROTOCOLS.end() + 1;
    let daemon = uds_mock::spawn_with_protocol(beyond, |_m: &str, _p: Value| {
        Box::pin(async { Ok(json!({})) })
    })
    .await;
    let client = TrustyMemoryClient::new(daemon.socket());

    let err = client.probe_health().await.expect_err("must be refused");
    assert!(
        err.is::<trusty_common::memory_rpc::MemoryProtocolError>(),
        "got: {err:#}"
    );
    assert!(!err.is::<TrustyMemoryError>(), "got: {err:#}");
    assert!(!client.health_check().await);
}

/// Why (#13059): a daemon that accepts the call but never answers must not
/// read as "no memories"; with no fallback store it is trusty-memory being
/// unavailable.
/// What: a mock that answers the protocol check, then holds every call past a
/// 200 ms budget; the client's one call seam returns
/// [`TrustyMemoryError::Unavailable`] for the socket.
/// Test: this test.
#[tokio::test]
async fn a_call_that_times_out_is_unavailable_not_empty() {
    let daemon = uds_mock::spawn(|_m: &str, _p: Value| {
        Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            Ok(json!([]))
        })
    })
    .await;
    let client = TrustyMemoryClient::new(daemon.socket());

    let err = client
        .call(
            "memory.drawers_list",
            json!({ "palace_id": "p", "tag": "t", "limit": 1 }),
            std::time::Duration::from_millis(200),
        )
        .await
        .expect_err("a call past its budget must fail, not answer empty");
    assert!(
        matches!(
            err.downcast_ref::<TrustyMemoryError>(),
            Some(TrustyMemoryError::Unavailable { socket, .. }) if socket == daemon.socket()
        ),
        "got: {err:#}"
    );
}

/// Why (#13059): a reply the client cannot read must not become an empty
/// result either, and it is the daemon speaking, so it is not "unavailable".
/// What: a mock answering `memory.drawers_list` with an object where a drawer
/// list belongs; `get` fails with the parse error, not `Ok(None)` and not
/// [`TrustyMemoryError::Unavailable`].
/// Test: this test.
#[tokio::test]
async fn a_malformed_reply_is_an_error_not_an_empty_read() {
    let daemon = uds_mock::spawn(|_m: &str, _p: Value| {
        Box::pin(async { Ok(json!({ "not": "a drawer list" })) })
    })
    .await;
    let client = TrustyMemoryClient::new(daemon.socket());

    let err = client
        .get(Segment::Brief, "k")
        .await
        .expect_err("a malformed reply must fail, not answer None");
    assert!(
        format!("{err:#}").contains("parsing drawers response"),
        "got: {err:#}"
    );
    assert!(!err.is::<TrustyMemoryError>(), "got: {err:#}");
}
