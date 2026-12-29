//! Palace and drawer CRUD, and the absent-vs-undeterminable split on open.
//!
//! Why this file exists (#6286): these tests lived in `web::tests::
//! palace_tests`, `palace_crud_tests` and `palace_open_error_tests`, and drove
//! an in-process axum router that ADR-0032 retired. Almost none of what they
//! asserted was about HTTP — every one of them called a `MemoryService` method
//! through a route that did nothing but decode the path and re-encode the
//! result. They now call `MemoryService` directly.
//!
//! **The status codes became `ServiceError` variants, one for one.** 404 is
//! `NotFound`, 409 is `Conflict`, 400 is `BadRequest`, 500 is `Internal`, and
//! 200/204 is `Ok`. Nothing was widened or dropped: #5549's whole point is that
//! `NotFound` and `Internal` are different answers, and that distinction is
//! what these tests still assert.
//!
//! **The names are unchanged, including the ones that say `404` and `500`.**
//! Those numbers are how #5549 and #180 are written up in their own issues, so
//! the name still points a reader at the defect it guards — and keeping them
//! means every `Test:` pointer in `service/core.rs` still resolves.
//!
//! Two tests are NOT here, because what they asserted no longer exists:
//! `memories_alias_routes_to_drawers` pinned that `…/memories` and `…/drawers`
//! reached the same handler, and `unknown_api_returns_404` pinned that an
//! unregistered path 404s. A listener with no paths can be asked neither.
//! `transport::uds::tests`' `rpc_reports_method_not_found_for_an_unknown_method`
//! is the second one's replacement on the surface that does exist.
//!
//! Test: run with `cargo test -p trusty-memory service::core_tests`.

use serde_json::json;

use crate::service::{
    CreateDrawerBody, CreatePalaceBody, ListDrawersQuery, MemoryService, ServiceError,
};
use crate::{ActivitySource, AppState};

/// Build a fresh `AppState` rooted in an ephemeral tempdir.
///
/// Lifted from the retired `web::tests` module, which is where every test in
/// this file used to get it.
fn test_state() -> AppState {
    // Seed the process-wide embedder cell with the mock: under per-test process
    // isolation each test gets a virgin cell and would otherwise reach for the
    // real ONNX model (#4413). Idempotent, so calling it here is free.
    crate::engine::retrieval::seed_shared_embedder_with_mock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    std::mem::forget(tmp);
    // #88: bypass the project-slug enforcement gate so a test can name a palace
    // freely without a real project root on disk.
    // SAFETY: every test in this process wants the same idempotent "1".
    unsafe {
        std::env::set_var("TRUSTY_SKIP_PALACE_ENFORCEMENT", "1");
    }
    let state = AppState::new(root);
    // #911: flip past the warming preflight so writes run.
    state.set_ready();
    state
}

/// A `MemoryService` over a fresh state, plus the state itself.
fn service() -> (MemoryService, AppState) {
    let state = test_state();
    (MemoryService::new(state.clone()), state)
}

/// The body `POST /api/v1/palaces` used to carry.
fn palace_body(name: &str) -> CreatePalaceBody {
    CreatePalaceBody {
        name: name.to_string(),
        description: None,
        cwd: None,
        force: false,
    }
}

/// The body `POST …/drawers` used to carry, with only `content` set.
fn drawer_body(content: &str) -> CreateDrawerBody {
    CreateDrawerBody {
        content: content.to_string(),
        room: None,
        tags: Vec::new(),
        importance: None,
        force: None,
    }
}

/// Attribution for a write with no caller-supplied identity — what an
/// unadorned request produced when the `X-Trusty-Client-*` headers were absent.
fn default_creator() -> crate::attribution::CreatorInfo {
    crate::transport::methods::CallerParams::default().creator()
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

/// Why: the console header and external tooling read `version` and the palace
/// count off this payload; a field that changed type or vanished would break
/// them silently.
/// Test: itself.
#[tokio::test]
async fn status_endpoint_returns_payload() {
    let (svc, _state) = service();
    let payload = serde_json::to_value(svc.status().await).expect("status serialises");
    assert!(payload["version"].is_string());
    assert_eq!(payload["palace_count"], 0);
}

/// Why: the dashboard's top-row stats render the `total_*` counters directly,
/// so they must be present and zero on an empty data root rather than absent —
/// otherwise the UI has to special-case a missing field.
/// Test: itself.
#[tokio::test]
async fn status_includes_total_counters() {
    let (svc, _state) = service();
    let payload = serde_json::to_value(svc.status().await).expect("status serialises");
    assert_eq!(payload["total_drawers"], 0);
    assert_eq!(payload["total_vectors"], 0);
    assert_eq!(payload["total_kg_triples"], 0);
}

// ---------------------------------------------------------------------------
// Palace CRUD
// ---------------------------------------------------------------------------

/// Why: the round trip is the base case — a palace that is created and then
/// not listed would break every consumer at once.
/// Test: itself.
#[tokio::test]
async fn create_then_list_palace() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("web-test"), ActivitySource::Http)
        .await
        .expect("create");

    let palaces = svc.list_palaces().await.expect("list");
    assert!(palaces.iter().any(|p| p.id == "web-test"));
}

/// Why: the operator TUI's MEMORY tab reads `node_count`, `edge_count`,
/// `community_count` and `is_compacting` straight off the palace list. If any
/// disappears or changes type the counters break silently, so the shape is
/// pinned here.
/// Test: itself.
#[tokio::test]
async fn palace_list_includes_graph_counts() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("graph-counts"), ActivitySource::Http)
        .await
        .expect("create");

    let listed = serde_json::to_value(svc.list_palaces().await.expect("list"))
        .expect("palace list serialises");
    let row = listed
        .as_array()
        .expect("array")
        .iter()
        .find(|p| p["id"] == "graph-counts")
        .expect("created palace must appear in the list")
        .clone();

    assert_eq!(row["node_count"].as_u64(), Some(0));
    assert_eq!(row["edge_count"].as_u64(), Some(0));
    assert_eq!(row["community_count"].as_u64(), Some(0));
    assert_eq!(row["is_compacting"].as_bool(), Some(false));
}

/// Why (#180): the happy path — an empty palace deletes, stops resolving, and
/// its directory goes with it. The on-disk assertion is the one that catches a
/// delete that only forgot the registry entry.
/// Test: itself.
#[tokio::test]
async fn delete_palace_removes_dir_when_empty() {
    let (svc, state) = service();
    svc.create_palace(palace_body("to-delete"), ActivitySource::Http)
        .await
        .expect("create");

    // `force` defaults to false; a fresh palace has no drawers, so the conflict
    // guard does not fire.
    svc.delete_palace("to-delete", false)
        .await
        .expect("an empty palace deletes without force");

    assert!(
        matches!(
            svc.get_palace("to-delete").await,
            Err(ServiceError::NotFound(_))
        ),
        "a deleted palace must stop resolving"
    );

    let palace_dir = state.data_root.join("to-delete");
    assert!(
        !palace_dir.exists(),
        "palace dir should be removed: {}",
        palace_dir.display()
    );
}

/// Why (#180): without `force` a palace that still holds drawers must be
/// refused, or a stray delete drops hours of memory in one call. `Conflict` is
/// the answer because the request is well formed and the STATE says no.
/// Test: itself.
#[tokio::test]
async fn delete_palace_refuses_when_drawers_present() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("keep-me"), ActivitySource::Http)
        .await
        .expect("create");
    svc.create_drawer(
        "keep-me",
        drawer_body("Important fact that should not be deleted accidentally."),
        default_creator(),
        ActivitySource::Http,
    )
    .await
    .expect("seed a drawer so the conflict guard fires");

    assert!(
        matches!(
            svc.delete_palace("keep-me", false).await,
            Err(ServiceError::Conflict(_))
        ),
        "a populated palace must be refused without force"
    );

    // And the palace is still there.
    svc.get_palace("keep-me")
        .await
        .expect("a refused delete must leave the palace resolvable");
}

/// Why (#8434): a palace whose live store is empty can still hold the only
/// copy of drawers in a legacy SQLite `kg.db`, or a quarantined redb 2.x
/// store. A non-force delete must refuse both and leave the files in place;
/// `force` still deletes. The legacy refusal wins over the has-drawers one
/// even when live drawers exist, since that one's force hint would steer a
/// caller into destroying the legacy data.
/// Test: itself.
#[tokio::test]
async fn delete_palace_refuses_while_legacy_kg_holds_unimported_drawers() {
    use crate::commands::legacy_kg::tests::write_legacy_kg;
    let (svc, state) = service();
    for (name, quarantine_only, with_live) in [
        ("stranded-kg", false, false),
        ("stranded-v2", true, false),
        ("stranded-kg-live", false, true),
    ] {
        svc.create_palace(palace_body(name), ActivitySource::Http)
            .await
            .expect("create");
        if with_live {
            svc.create_drawer(
                name,
                drawer_body("A live fact beside the legacy kg.db."),
                default_creator(),
                ActivitySource::Http,
            )
            .await
            .expect("seed a live drawer");
        }
        let dir = state.data_root.join(name);
        let marker = if quarantine_only {
            std::fs::write(dir.join("kg.redb.v2-incompatible"), b"redb2").expect("write");
            dir.join("kg.redb.v2-incompatible")
        } else {
            write_legacy_kg(
                &dir,
                &[(
                    "0b0f5d7e-1d7b-4c35-9a52-4f3f7f2f0a09",
                    "a fact only kg.db holds",
                    "2026-04-01T09:00:00Z",
                )],
            );
            dir.join("kg.db")
        };

        match svc.delete_palace(name, false).await {
            Err(ServiceError::Conflict(msg)) => {
                assert!(msg.contains("Palace holds legacy data"), "{name}: {msg}");
                assert!(
                    !msg.contains("force"),
                    "{name}: must not steer to force: {msg}"
                );
            }
            other => panic!("{name}: expected a legacy-data conflict, got {other:?}"),
        }
        assert!(
            marker.exists(),
            "{name}: a refused delete removed legacy data"
        );

        svc.delete_palace(name, true)
            .await
            .expect("force still deletes");
        assert!(!dir.exists());
    }
}

/// Why (#8434): the emptiness check must fail closed. A palace that cannot be
/// opened, or whose drawer table loaded degraded, has not been shown empty, so
/// a non-force delete refuses it; `force` still deletes.
/// Test: itself.
#[tokio::test]
async fn delete_palace_refuses_when_open_fails_or_load_is_degraded() {
    use crate::engine::palace::{Palace, PalaceId};
    use crate::engine::store::PalaceStore;
    use crate::engine::store::kg_redb::KgStoreRedb;
    use crate::engine::store::kg_store::DRAWERS;
    let (svc, state) = service();
    for (name, degraded) in [("unopenable", false), ("degraded", true)] {
        // Persist the palace without opening it, so no handle holds kg.redb.
        let dir = state.data_root.join(name);
        std::fs::create_dir_all(&dir).expect("mkdir");
        PalaceStore::save_palace(&Palace {
            id: PalaceId::new(name),
            name: name.into(),
            description: None,
            created_at: chrono::Utc::now(),
            data_dir: dir.clone(),
        })
        .expect("save palace");
        if degraded {
            // A DRAWERS row whose value cannot decode: the open skips it.
            drop(KgStoreRedb::open(&dir.join("kg.redb")).expect("init kg.redb"));
            let db = redb::Database::create(dir.join("kg.redb")).expect("open kg.redb");
            let wtx = db.begin_write().expect("begin write");
            wtx.open_table(DRAWERS)
                .expect("drawers table")
                .insert(
                    uuid::Uuid::new_v4().as_bytes().as_slice(),
                    [0xFF_u8; 4].as_slice(),
                )
                .expect("insert corrupt row");
            wtx.commit().expect("commit");
        } else {
            // identity.txt as a directory makes the palace open fail.
            std::fs::create_dir_all(dir.join("identity.txt")).expect("mkdir");
        }

        // Distinct texts, so each case proves its own refusal.
        let expected = if degraded {
            "drawer table loaded degraded"
        } else {
            "could not be opened"
        };
        match svc.delete_palace(name, false).await {
            Err(ServiceError::Conflict(msg)) => assert!(msg.contains(expected), "{name}: {msg}"),
            other => panic!("{name}: expected a conflict, got {other:?}"),
        }
        assert!(dir.exists(), "{name}: a refused delete removed the palace");

        svc.delete_palace(name, true)
            .await
            .expect("force still deletes");
        assert!(!dir.exists());
    }
}

/// Why (#180): `force` is the explicit destructive opt-in — the conflict guard
/// must yield to it and the palace must vanish with its drawers.
/// Test: itself.
#[tokio::test]
async fn delete_palace_force_removes_populated_palace() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("force-delete"), ActivitySource::Http)
        .await
        .expect("create");
    svc.create_drawer(
        "force-delete",
        drawer_body("Sacrificial drawer for the force-delete path."),
        default_creator(),
        ActivitySource::Http,
    )
    .await
    .expect("seed a drawer");

    svc.delete_palace("force-delete", true)
        .await
        .expect("force must override the conflict guard");

    assert!(
        matches!(
            svc.get_palace("force-delete").await,
            Err(ServiceError::NotFound(_))
        ),
        "a force-deleted palace must stop resolving"
    );
}

/// Why (#180): deleting an id nobody created must be `NotFound`, so an
/// idempotent retry is distinguishable from the drawers-present precondition.
/// Test: itself.
#[tokio::test]
async fn delete_palace_returns_not_found_for_missing_id() {
    let (svc, _state) = service();
    assert!(matches!(
        svc.delete_palace("never-existed", false).await,
        Err(ServiceError::NotFound(_))
    ));
}

/// Why (#180 follow-up): an operator must be able to relabel a palace without
/// re-creating it — which would lose every drawer, vector and triple. Only the
/// display name moves; the id is the directory and is immutable.
/// Test: itself.
#[tokio::test]
async fn update_palace_name_renames_palace() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("rename-me"), ActivitySource::Http)
        .await
        .expect("create");

    let updated = svc
        .update_palace_name_typed("rename-me", "New Display Name")
        .await
        .expect("rename");
    assert_eq!(updated["id"].as_str(), Some("rename-me"));
    assert_eq!(updated["name"].as_str(), Some("New Display Name"));

    // Re-read, so the assertion is about what reached disk rather than what the
    // call happened to return.
    let reread = svc.get_palace("rename-me").await.expect("get");
    assert_eq!(reread.id, "rename-me");
    assert_eq!(reread.name, "New Display Name");
}

/// Why (#180 follow-up): an empty or whitespace-only name would leave the
/// dashboard with a blank label. `BadRequest` says the request was well formed
/// and the VALUE is not.
/// Test: itself.
#[tokio::test]
async fn update_palace_name_rejects_empty_name() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("keep-name"), ActivitySource::Http)
        .await
        .expect("create");

    assert!(matches!(
        svc.update_palace_name_typed("keep-name", "   ").await,
        Err(ServiceError::BadRequest(_))
    ));
}

/// Why (#180 follow-up): renaming an id nobody created must surface, not
/// silently no-op, or a typo in the id looks like a successful rename.
/// Test: itself.
#[tokio::test]
async fn update_palace_name_returns_not_found_for_missing_id() {
    let (svc, _state) = service();
    assert!(matches!(
        svc.update_palace_name_typed("no-such-palace", "irrelevant")
            .await,
        Err(ServiceError::NotFound(_))
    ));
}

/// Why (#5549): hardening `load_palace` to tell absent from undeterminable
/// buys nothing if the caller flattens the distinction again.
/// `update_palace_name_typed` mapped EVERY `PalaceStoreError` through
/// `NotFound`, so a palace whose `palace.json` could not be stat'd was reported
/// as one that does not exist — for a denial or a transient `EIO` that
/// established no such thing.
/// What: creates a palace, strips its directory to mode 000 so stat of the
/// metadata inside is denied, and renames it. Asserts `Internal` and
/// specifically NOT `NotFound`. Panics rather than passing vacuously if the
/// denial does not take hold.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn update_palace_name_reports_an_unstattable_palace_as_internal() {
    let (svc, state) = service();
    svc.create_palace(palace_body("locked-palace"), ActivitySource::Http)
        .await
        .expect("create");

    let palace_dir = state.data_root.join("locked-palace");
    let _restore = deny_statting_metadata(&palace_dir);

    match svc
        .update_palace_name_typed("locked-palace", "New Display Name")
        .await
    {
        Err(ServiceError::NotFound(m)) => panic!(
            "a palace whose metadata cannot be stat'd was reported as absent — that is the \
             #5549 coercion re-created at the caller: {m}"
        ),
        Err(ServiceError::Internal(_)) => {}
        other => panic!("expected Internal, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Drawer CRUD
// ---------------------------------------------------------------------------

/// Why (#5231): deleting a drawer id that was never stored answered success —
/// identical to a real delete — because `PalaceHandle::forget` returned `Ok`
/// either way. `delete_palace` has told the truth since #180; this path now
/// matches.
///
/// The malformed-id half of the original test is gone with the route: a
/// non-UUID used to be rejected by axum's path extractor, and a JSON-RPC
/// params struct takes a `String` the service parses. That parse is covered by
/// `transport::methods::chat`'s `message_mark_read`, which is the other caller
/// that takes a drawer id as text.
/// Test: itself.
#[tokio::test]
async fn delete_drawer_404s_for_an_unknown_drawer_id() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("ghost-drawer"), ActivitySource::Http)
        .await
        .expect("create");

    assert!(
        matches!(
            svc.delete_drawer(
                "ghost-drawer",
                "deadbeef-0000-4000-8000-000000000000",
                ActivitySource::Http,
            )
            .await,
            Err(ServiceError::NotFound(_))
        ),
        "an unknown drawer id must be refused, not silently succeed"
    );
}

/// Collects formatted log output so a test can assert on what reached the log.
/// #9421: shared with `tools::recall_supersede_tests`.
#[derive(Clone, Default)]
pub(crate) struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl LogCapture {
    /// Capture `info` and above on this thread until the guard drops.
    pub(crate) fn install() -> (Self, tracing::subscriber::DefaultGuard) {
        let cap = Self::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(cap.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        (cap, tracing::subscriber::set_default(subscriber))
    }

    /// The log lines that name `needle`.
    pub(crate) fn lines_naming(&self, needle: &str) -> Vec<String> {
        let bytes = self.0.lock().map(|b| b.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|l| l.contains(needle))
            .map(str::to_string)
            .collect()
    }
}

impl std::io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut b) = self.0.lock() {
            b.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = LogCapture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Assert exactly one `#8729` `INFO` line names `drawer`, with the resolved
/// `palace` id, the `requested` spelling and `source` as fields.
#[track_caller]
fn assert_one_forget_line(
    log: &LogCapture,
    drawer: &str,
    palace: &str,
    requested: &str,
    source: &str,
) {
    let lines: Vec<String> = log
        .lines_naming(drawer)
        .into_iter()
        .filter(|l| l.contains("#8729"))
        .collect();
    assert_eq!(lines.len(), 1, "one log line per removal: {lines:?}");
    let palace = format!("palace={palace} ");
    let requested = format!("requested={requested} ");
    let source = format!("source={source}");
    for needle in ["INFO", &palace, &requested, &source] {
        assert!(
            lines[0].contains(needle),
            "missing {needle} in {}",
            lines[0]
        );
    }
}

/// Why (#8729, owner ruling "Add the guard"): a user-initiated forget left no
/// trace in the daemon log, so a drawer gone from a palace could not be told
/// apart from a silent maintenance deletion. Both user paths now log the
/// palace, drawer id and caller at `info` — on a real removal only. Both calls
/// go through an alias, so the line must carry the resolved id as `palace`
/// (the bm25 lane's and the maintenance journal's key, #5036) and the alias
/// as `requested`.
/// Test: itself.
#[tokio::test]
async fn a_user_forget_logs_palace_drawer_and_source_once_deleted() {
    let (svc, state) = service();
    let canonical = svc
        .create_palace(palace_body("forget-log"), ActivitySource::Http)
        .await
        .expect("create");
    trusty_common::palace_alias::PalaceAliasStore::register_alias(
        &state.data_root,
        "fl-alias",
        &canonical,
    )
    .expect("register_alias");
    let mut ids = Vec::new();
    for text in [
        "the forget audit line names the palace drawer and caller for http",
        "the forget audit line names the palace drawer and caller for mcp",
    ] {
        let id = svc
            .create_drawer(
                "forget-log",
                drawer_body(text),
                default_creator(),
                ActivitySource::Http,
            )
            .await
            .expect("create drawer");
        ids.push(id.to_string());
    }

    let (log, _guard) = LogCapture::install();
    svc.delete_drawer("fl-alias", &ids[0], ActivitySource::Http)
        .await
        .expect("delete over the service");
    assert_one_forget_line(&log, &ids[0], &canonical, "fl-alias", "http");
    crate::tools::dispatch_tool(
        &state,
        "memory_forget",
        json!({ "palace": "fl-alias", "drawer_id": ids[1] }),
    )
    .await
    .expect("memory_forget");
    assert_one_forget_line(&log, &ids[1], &canonical, "fl-alias", "mcp");

    // A no-op forget is not a removal and logs nothing.
    let ghost = "deadbeef-0000-4000-8000-000000000000";
    let _ = svc
        .delete_drawer("forget-log", ghost, ActivitySource::Http)
        .await;
    assert!(log.lines_naming(ghost).is_empty(), "no line for a no-op");
}

/// Why (#8729): `forget` removes the drawer from the primary store before the
/// lexical delete runs. When the log line sat after that delete's `?`, a
/// failing lane returned an error for a drawer that was already gone and left
/// no trace of the removal.
/// What: writes two drawers with the lane off, plants a FILE where
/// `<data_root>/<palace>/bm25/` must go (the seam
/// `forget_fails_loudly_when_the_lexical_lane_cannot_confirm_the_delete`
/// uses), arms a real lane, then forgets one drawer per user path. Each call
/// must fail and still log its removal exactly once.
/// Test: itself.
#[tokio::test]
async fn a_user_forget_is_logged_even_when_the_lexical_delete_fails() {
    let (svc, state) = service();
    let palace = svc
        .create_palace(palace_body("forget-lane-down"), ActivitySource::Http)
        .await
        .expect("create");
    let mut ids = Vec::new();
    for text in [
        "a removal over the service is logged when the lexical lane is down",
        "a removal over mcp is logged when the lexical lane is down as well",
    ] {
        let id = svc
            .create_drawer(
                &palace,
                drawer_body(text),
                default_creator(),
                ActivitySource::Http,
            )
            .await
            .expect("create drawer");
        ids.push(id.to_string());
    }

    let root = state.data_root.clone();
    std::fs::create_dir_all(root.join(&palace)).expect("palace dir");
    std::fs::write(root.join(&palace).join("bm25"), b"a file, not a directory")
        .expect("block the corpus dir");
    let state = state.with_bm25_lane(crate::bm25_lane::Bm25Lane::with_limits(root, 3, None));
    let svc = MemoryService::new(state.clone());

    let (log, _guard) = LogCapture::install();
    let err = svc
        .delete_drawer(&palace, &ids[0], ActivitySource::Http)
        .await
        .expect_err("the lexical delete cannot succeed");
    assert!(matches!(err, ServiceError::Internal(_)), "{err:?}");
    assert_one_forget_line(&log, &ids[0], &palace, &palace, "http");

    crate::tools::dispatch_tool(
        &state,
        "memory_forget",
        json!({ "palace": palace, "drawer_id": ids[1] }),
    )
    .await
    .expect_err("the lexical delete cannot succeed");
    assert_one_forget_line(&log, &ids[1], &palace, &palace, "mcp");
}

/// Why (#3225): `content` runs the signal/noise QUALITY gate by default, and a
/// JSON-shaped payload is a designed rejection target —
/// `non_alphabetic_ratio` counts braces, quotes, colons and digits. This proves
/// the gate is still active for a caller that does not opt out.
/// Test: itself; paired with the `force` test below.
#[tokio::test]
async fn create_drawer_rejects_json_content_without_force() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("force-gate-reject"), ActivitySource::Http)
        .await
        .expect("create");

    let result = svc
        .create_drawer(
            "force-gate-reject",
            drawer_body(r#"{"score":0.42,"id":"a1b2","tier":3}"#),
            default_creator(),
            ActivitySource::Http,
        )
        .await;
    assert!(
        result.is_err(),
        "JSON-shaped content without `force` must still be rejected by the quality gate"
    );
}

/// Why (#3225): `force: true` must reach `RememberOptions::force` and bypass
/// the QUALITY gate for exactly the content shape the test above proves is
/// rejected without it. trusty-assistants' client JSON-serialises its payload as
/// `content` for lossless round-tripping and would otherwise fail every write.
/// Test: itself.
#[tokio::test]
async fn create_drawer_force_bypasses_quality_gate_for_json_content() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("force-gate-accept"), ActivitySource::Http)
        .await
        .expect("create");

    let mut body = drawer_body(r#"{"score":0.42,"id":"a1b2","tier":3}"#);
    body.force = Some(true);
    svc.create_drawer(
        "force-gate-accept",
        body,
        default_creator(),
        ActivitySource::Http,
    )
    .await
    .expect("`force: true` must bypass the quality gate for JSON-shaped content");
}

/// Why (#133): PR #106 wired auto-KG-extraction only into the MCP path, so a
/// write through the other surface silently left the palace's graph empty. The
/// route is gone; `MemoryService::create_drawer` is the function that carried
/// the defect and still carries the fix.
/// What: writes a drawer with tags, a room and a `#hashtag`, then reads the
/// graph and asserts the auto-provenance triples landed. The tag `test` is on
/// the extraction deny-list (#278), so the fixture uses `backend`.
/// Test: itself.
#[tokio::test]
async fn http_create_drawer_runs_auto_kg_extraction() {
    let (svc, _state) = service();
    svc.create_palace(palace_body("kgauto-http"), ActivitySource::Http)
        .await
        .expect("create");

    let body = CreateDrawerBody {
        content: "trusty-memory is a Rust crate that ships an MCP server. \
                  It tracks #mcp and #rust topics with care."
            .to_string(),
        room: Some("Backend".to_string()),
        tags: vec!["backend".to_string(), "kg".to_string()],
        importance: Some(0.5),
        force: None,
    };
    svc.create_drawer("kgauto-http", body, default_creator(), ActivitySource::Http)
        .await
        .expect("create_drawer");

    let graph = svc.kg_graph("kgauto-http").await.expect("kg_graph");
    assert!(
        !graph.triples.is_empty(),
        "a drawer written through this path must populate the KG; got an empty graph"
    );
    let auto: Vec<_> = graph
        .triples
        .iter()
        .filter(|t| t.provenance.as_deref() == Some(crate::kg_extract::AUTO_PROVENANCE))
        .collect();
    assert!(
        !auto.is_empty(),
        "expected at least one auto-extracted triple; got: {:?}",
        graph.triples
    );
    assert!(
        auto.iter().any(|t| t.subject == "tag:backend"),
        "expected a `tag:backend` auto-extracted edge, got: {auto:?}"
    );
    assert!(
        auto.iter().any(|t| t.predicate == "mentioned-in"),
        "expected at least one #hashtag mention triple, got: {auto:?}"
    );
}

// ---------------------------------------------------------------------------
// open_handle: absent vs undeterminable (#5549, ADR-0045)
// ---------------------------------------------------------------------------

/// Restore a path's mode on drop, including while unwinding from a failed
/// assertion, so a locked path never outlives the test that locked it.
///
/// The mode is a field because the fixtures lock different kinds of path: a
/// regular `palace.json` (0o600) and the directory holding it (0o700), which
/// would be left untraversable by a file's mode.
#[cfg(unix)]
struct RestoreMode {
    path: std::path::PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestoreMode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

/// Make an existing palace's `palace.json` present and stattable but
/// unreadable — `load_palace`'s `try_exists` probe succeeds and the
/// `std::fs::read` under it is denied, which is `PalaceStoreError::Io`.
#[cfg(unix)]
fn deny_reading_metadata(palace_dir: &std::path::Path) -> RestoreMode {
    use std::os::unix::fs::PermissionsExt;

    let target = palace_dir.join("palace.json");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o000)).unwrap();
    let restore = RestoreMode {
        path: target.clone(),
        mode: 0o600,
    };

    // Root bypasses the mode bits outright and some filesystems ignore them, so
    // confirm the denial actually took hold. A vacuous pass on a fail-open guard
    // is worse than no test at all.
    match std::fs::read(&target) {
        Ok(_) => panic!(
            "cannot exercise #5549: {} is still readable at mode 000. Run this suite as a \
             non-root user on a filesystem that honours POSIX permission bits.",
            target.display()
        ),
        Err(e) => assert_eq!(
            e.kind(),
            std::io::ErrorKind::PermissionDenied,
            "expected the locked palace.json to deny reads, got {e}"
        ),
    }
    restore
}

/// Make an existing palace's `palace.json` undeterminable — the probe for
/// whether it is even there fails.
///
/// Why (#5574): `load_palace` used to guard with `Path::exists()`, which is
/// `fs::metadata(..).is_ok()`, so this shape returned `NotFound` and could not
/// reach the branch under test. #5574 switched that guard to `try_exists()`, so
/// a denied stat now raises `Io` — and that the two changes compose is a claim
/// about a live code path, so it is asserted rather than inferred.
#[cfg(unix)]
fn deny_statting_metadata(palace_dir: &std::path::Path) -> RestoreMode {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(palace_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let restore = RestoreMode {
        path: palace_dir.to_path_buf(),
        mode: 0o700,
    };

    // Same vacuous-pass guard as above, against the probe `load_palace` actually
    // makes rather than the read below it.
    let target = palace_dir.join("palace.json");
    match target.try_exists() {
        Ok(_) => panic!(
            "cannot exercise #5549: {} is still stattable with its directory at mode 000. Run \
             this suite as a non-root user on a filesystem that honours POSIX permission bits.",
            target.display()
        ),
        Err(e) => assert_eq!(
            e.kind(),
            std::io::ErrorKind::PermissionDenied,
            "expected the locked directory to deny statting palace.json, got {e}"
        ),
    }
    restore
}

/// Create `id` and evict its cached handle, returning the on-disk directory.
///
/// Why the eviction: creating the palace leaves a live handle in the registry,
/// which would satisfy every later open without touching disk — and the point
/// of these tests is what happens when disk says no.
#[cfg(unix)]
async fn create_and_evict(svc: &MemoryService, state: &AppState, id: &str) -> std::path::PathBuf {
    svc.create_palace(palace_body(id), ActivitySource::Http)
        .await
        .expect("palace create must succeed");
    state
        .registry
        .remove(&crate::engine::palace::PalaceId::new(id));
    state.data_root.join(id)
}

/// Why (#5549, ADR-0045): `MemoryService::open_handle` mapped every open
/// failure to `NotFound`. It is the helper every KG read, the drawer CRUD and
/// per-palace recall funnel through, so the coercion reached far more of the
/// surface than the two `update_palace_name` sites #5574 fixed.
/// What: locks a real palace's metadata against reads and asserts the open
/// reports `Internal`, and specifically NOT `NotFound`. The direction is the
/// point, not merely that it failed.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn unreadable_palace_is_500_not_404_at_the_service_open_handle() {
    let (svc, state) = service();
    let dir = create_and_evict(&svc, &state, "unreadable-svc").await;
    let _restore = deny_reading_metadata(&dir);

    match svc
        .list_drawers("unreadable-svc", ListDrawersQuery::default())
        .await
    {
        Err(ServiceError::NotFound(m)) => panic!(
            "a palace whose metadata cannot be read was reported as absent — that is the \
             #5549 coercion at MemoryService::open_handle: {m}"
        ),
        Err(ServiceError::Internal(_)) => {}
        other => panic!("expected Internal, got {other:?}"),
    }
}

/// Why (#5549, ADR-0045): the second undeterminable shape, and the one that
/// only became reachable when #5574 merged — `load_palace` used to answer
/// `NotFound` for a `palace.json` it could not stat.
/// What: locks the palace's DIRECTORY so the stat probe itself is denied, and
/// asserts `Internal` rather than `NotFound`.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn unstattable_palace_is_500_not_404_at_the_service_open_handle() {
    let (svc, state) = service();
    let dir = create_and_evict(&svc, &state, "unstattable-svc").await;
    let _restore = deny_statting_metadata(&dir);

    match svc
        .list_drawers("unstattable-svc", ListDrawersQuery::default())
        .await
    {
        Err(ServiceError::NotFound(m)) => panic!(
            "a palace whose metadata could not even be statted was reported as absent — #5574 \
             made that an Io error at load_palace, and open_handle flattened it back: {m}"
        ),
        Err(ServiceError::Internal(_)) => {}
        other => panic!("expected Internal, got {other:?}"),
    }
}

/// Why (#5549, ADR-0045 decision 3): the fix must not turn a genuine absence
/// into an internal error. `NotFound` keeps its benign meaning — otherwise
/// every typo in a palace name becomes an opaque server fault.
/// What: asks both helpers for an id no palace was ever created under and
/// asserts `NotFound` from each. `transport::api_error::open_handle` is the
/// second helper; it used to be `web::error::open_handle` and serves the same
/// callers the `/api/v1/kg/*` and `/api/v1/messages` routes did. Uses no
/// permission bits, so it runs on any platform and under any uid.
/// Test: itself.
#[tokio::test]
async fn absent_palace_is_still_404_at_both_open_handles() {
    let (svc, state) = service();

    assert!(
        matches!(
            svc.open_handle("never-created"),
            Err(ServiceError::NotFound(_))
        ),
        "an absent palace must still be NotFound at MemoryService::open_handle"
    );

    let via_api = crate::transport::api_error::open_handle(&state, "never-created")
        .err()
        .expect("an absent palace cannot be opened");
    assert_eq!(
        via_api.kind,
        crate::transport::ErrorKind::NotFound,
        "an absent palace must still be NotFound at transport::api_error::open_handle: {}",
        via_api.message
    );
}

/// Save palace `id` under `root` with a `palace.json` mirror naming a format
/// newer than this binary reads, and return the `palace.json` path.
///
/// Why (#9665): the fixture `format_too_new_maps_to_refused_error_naming_variant`
/// uses, shared by the service and the JSON-RPC wire tests.
pub(crate) fn seed_too_new_palace(root: &std::path::Path, id: &str) -> std::path::PathBuf {
    use crate::engine::palace::{Palace, PalaceId};
    use crate::engine::store::PalaceStore;
    let dir = root.join(id);
    PalaceStore::save_palace(&Palace {
        id: PalaceId::new(id),
        name: id.to_string(),
        description: None,
        created_at: chrono::Utc::now(),
        data_dir: dir.clone(),
    })
    .expect("save palace");
    let path = dir.join("palace.json");
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
    doc["format_version"] = json!(u32::MAX);
    std::fs::write(&path, serde_json::to_vec(&doc).expect("encode")).expect("write");
    path
}

/// Every open error a mapper must classify, as `(name, error, is_refusal)`.
///
/// Why (#9665): one list, so the service and wire mappers are pinned to the
/// same six `Format*` refusals and the same non-refusals. Each error carries
/// the `open palace` context `open_palace_handle_within` adds.
pub(crate) fn open_errors() -> Vec<(&'static str, anyhow::Error, bool)> {
    use crate::engine::store::PalaceStoreError as E;
    let p = || "p".to_string();
    let path = || std::path::PathBuf::from("/x/p");
    let io = || std::io::Error::other("disk");
    let all: Vec<(E, bool)> = vec![
        (
            E::FormatTooNew {
                palace: p(),
                found: 9,
                supported: 1,
            },
            true,
        ),
        (
            E::FormatNeedsMigration {
                palace: p(),
                found: 1,
                supported: 2,
            },
            true,
        ),
        (
            E::FormatTooOld {
                palace: p(),
                found: 1,
                supported: 3,
            },
            true,
        ),
        (
            E::FormatMarkerMismatch {
                palace: p(),
                marker: 1,
                mirror: 2,
            },
            true,
        ),
        (
            E::FormatMarkerUnreadable {
                palace: p(),
                path: path(),
                reason: "torn".into(),
            },
            true,
        ),
        (
            E::FormatMigrationFailed {
                palace: p(),
                from: 1,
                to: 2,
                reason: "x".into(),
            },
            true,
        ),
        (
            E::BackupFailed {
                path: path(),
                source: io(),
            },
            false,
        ),
        (
            E::BackupVerifyMismatch {
                file: path(),
                expected: "a".into(),
                actual: "b".into(),
            },
            false,
        ),
        (
            E::InsufficientSpace {
                path: path(),
                needed: 2,
                available: 1,
            },
            false,
        ),
        (
            E::Io {
                path: path(),
                source: io(),
            },
            false,
        ),
        (
            E::Json {
                path: path(),
                source: serde_json::from_str::<u8>("x").unwrap_err(),
            },
            false,
        ),
    ];
    let mut out: Vec<(&'static str, anyhow::Error, bool)> = all
        .into_iter()
        .map(|(e, refusal)| {
            let name = e.variant_name();
            (
                name,
                anyhow::Error::from(e).context("open palace p"),
                refusal,
            )
        })
        .collect();
    out.push(("plain", anyhow::anyhow!("redb lock held"), false));
    out
}

/// Why (#9665): `MemoryService::open_handle` sent a format refusal to
/// `Internal`, so the folded RPC and service routes answered `-32603` for a
/// palace no retry can open.
/// What: maps every entry of `open_errors` through `open_failure` (refusals to
/// `Conflict`, the rest to `Internal`), then opens a too-new palace through
/// `list_drawers` and checks it reaches the wire as `Refused`, bytes unchanged.
/// Test: itself.
#[tokio::test]
async fn format_too_new_is_a_conflict_at_the_service_open_handle() {
    for (name, e, refusal) in open_errors() {
        match (super::core_kg::open_failure("p", &e), refusal) {
            (ServiceError::Conflict(m), true) => assert!(m.contains(name), "{m}"),
            (ServiceError::Internal(_), false) => {}
            (other, _) => panic!("{name}: refusal={refusal}, got {other:?}"),
        }
    }

    let (svc, state) = service();
    let path = seed_too_new_palace(&state.data_root, "too-new-svc");
    let before = std::fs::read(&path).expect("read");
    let failure = svc
        .list_drawers("too-new-svc", ListDrawersQuery::default())
        .await
        .expect_err("a palace newer than this binary is refused");
    assert!(
        matches!(&failure, ServiceError::Conflict(m) if m.contains("FormatTooNew")),
        "{failure:?}"
    );
    let api = crate::transport::ApiError::from(failure);
    assert_eq!(
        api.kind,
        crate::transport::ErrorKind::Refused,
        "{}",
        api.message
    );
    assert_eq!(
        std::fs::read(&path).expect("read"),
        before,
        "palace.json changed"
    );
}

// ---------------------------------------------------------------------------
// Dream status
// ---------------------------------------------------------------------------

/// Why: the dashboard's first load hits this before any palace has dreamed, so
/// it must answer a well-shaped payload rather than erroring on the empty case.
/// Test: itself.
#[tokio::test]
async fn dream_status_empty_returns_nulls() {
    let (svc, _state) = service();
    let payload =
        serde_json::to_value(svc.dream_status_aggregate().await).expect("dream status serialises");
    assert!(payload["last_run_at"].is_null());
    assert_eq!(payload["merged"], 0);
    assert_eq!(payload["pruned"], 0);
}

/// Why: `memory.drawers_list` is the folded method that replaced the route, and
/// the params reshape — palace id from path segment to field — is the one thing
/// a service-level test cannot see.
/// Test: itself.
#[tokio::test]
async fn drawers_list_reads_through_the_folded_method() {
    let (svc, state) = service();
    svc.create_palace(palace_body("folded-list"), ActivitySource::Http)
        .await
        .expect("create");

    let listed = crate::transport::methods::palaces::list_drawers(
        &state,
        serde_json::from_value(json!({ "palace_id": "folded-list" })).expect("params decode"),
    )
    .await
    .expect("the folded method must read the same palace the service wrote");
    assert!(listed.is_array(), "drawers_list answers an array: {listed}");
}

/// Why (#6836): `list_palaces_with_counts` opens every palace on disk, and it
/// ran those opens inline on a tokio worker. On a many-palace install that
/// parks the executor for the whole sweep — every other request the daemon is
/// serving stops until the last palace is open.
/// What: a single-threaded runtime is the instrument. A concurrent heartbeat
/// samples `registry.len()` — how many palaces the sweep has opened so far —
/// and can only run when the executor is free. If the opens run inline the
/// heartbeat sees 0 before the loop and never again during it, so no partial
/// count is observable; with the opens on the blocking pool each per-palace
/// `await` releases the executor and the partial counts appear.
/// Test: itself. It fails on the pre-#6836 inline loop, where the recorded set
/// is `{0}`.
#[tokio::test]
async fn list_palaces_with_counts_opens_palaces_off_the_executor() {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    // Well under the registry's 64-handle LRU cap, so nothing is evicted
    // mid-sweep and `len()` only ever grows.
    const PALACES: usize = 12;

    let (svc, state) = service();
    for i in 0..PALACES {
        svc.create_palace(
            palace_body(&format!("sweep-exec-{i}")),
            ActivitySource::Http,
        )
        .await
        .expect("create palace");
    }
    let root = state.data_root.clone();
    drop(svc);
    drop(state);

    // A state that has opened nothing: every open in the sweep is a real one,
    // so `registry.len()` is a live count of the sweep's progress.
    let cold = AppState::new(root);
    cold.set_ready();
    assert!(
        cold.registry.list().is_empty(),
        "the fixture must start cold, or the handle count measures nothing"
    );

    let seen: Arc<Mutex<BTreeSet<usize>>> = Arc::new(Mutex::new(BTreeSet::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let heartbeat = {
        let seen = Arc::clone(&seen);
        let stop = Arc::clone(&stop);
        let registry = Arc::clone(&cold.registry);
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                seen.lock().expect("heartbeat lock").insert(registry.len());
                tokio::task::yield_now().await;
            }
        })
    };

    let rows = MemoryService::new(cold.clone())
        .list_palaces_with_counts()
        .await
        .expect("list_palaces_with_counts");
    stop.store(true, Ordering::Relaxed);
    heartbeat.await.expect("heartbeat task");

    assert_eq!(rows.len(), PALACES, "every palace must get a row: {rows:?}");
    assert!(
        rows.iter().all(|(_, row)| row.is_ok()),
        "every palace here is readable: {rows:?}"
    );

    let seen = seen.lock().expect("seen lock");
    let partial: Vec<usize> = seen
        .iter()
        .copied()
        .filter(|n| *n > 0 && *n < PALACES)
        .collect();
    assert!(
        !partial.is_empty(),
        "a concurrent task never saw the sweep part-way through, so the opens \
         ran on the executor thread and nothing else could make progress \
         (#6836). Handle counts observed: {seen:?}"
    );
}

/// Why (#9544, #11823): the registry refuses to create a palace under a live
/// alias name, which the service once answered as a conflict. Since #11823 an
/// existing alias is an existing palace: the create answers `exists` with the
/// alias target and still writes nothing.
/// What: creates a palace, registers an alias to it, then creates a palace
/// named after the alias. Asserts `Exists` with `alias_of` and that no
/// `palace.json` was written for the alias.
/// Test: itself.
#[tokio::test]
async fn create_palace_for_a_live_alias_answers_exists() {
    use crate::service::palace_create::PalaceCreateStatus;
    let (svc, state) = service();
    let canonical = svc
        .create_palace(palace_body("alias-target"), ActivitySource::Http)
        .await
        .expect("create");
    trusty_common::palace_alias::PalaceAliasStore::register_alias(
        &state.data_root,
        "alias-name",
        &canonical,
    )
    .expect("register_alias");

    let out = svc
        .create_palace_outcome(palace_body("alias-name"), ActivitySource::Http)
        .await
        .expect("a live alias name answers exists");
    assert_eq!(out.status, PalaceCreateStatus::Exists);
    assert_eq!(out.alias_of.as_deref(), Some("alias-target"));
    assert!(
        !state
            .data_root
            .join("alias-name")
            .join("palace.json")
            .exists(),
        "no palace.json may be written for the alias"
    );
}

/// The `NotFound` message every service entry point gives for palace `id`,
/// panicking on any other answer.
async fn not_found_messages(svc: &MemoryService, id: &str) -> Vec<(&'static str, String)> {
    let answers = [
        ("delete_palace", svc.delete_palace(id, false).await.err()),
        ("get_palace", svc.get_palace(id).await.err()),
        (
            "update_palace_name_typed",
            svc.update_palace_name_typed(id, "any name").await.err(),
        ),
        (
            "dream_status_for_palace",
            svc.dream_status_for_palace(id).await.err(),
        ),
    ];
    answers
        .into_iter()
        .map(|(site, answer)| match answer {
            Some(ServiceError::NotFound(message)) => (site, message),
            other => panic!("{site}: a missing palace must be NotFound, got {other:?}"),
        })
        .collect()
}

/// Why (#9751): a service `NotFound` for a palace carried the daemon's path
/// (`update_palace_name_typed`) or nothing a caller could act on
/// (`delete_palace`, `get_palace`, `dream_status_for_palace`). These entry
/// points now name the id and the capped list of existing palace ids.
/// `open_handle` is the per-prompt read path and answers the bare message.
/// What: 25 palaces exist; each entry point is asked for one that does not.
/// Test: itself.
#[tokio::test]
async fn absent_palace_is_named_with_existing_palaces_and_no_path_at_every_service_site() {
    let (svc, state) = service();
    crate::engine::palace_not_found_tests::seed_listed_palaces(&state.data_root, 25);
    for (site, message) in not_found_messages(&svc, "ghost-palace").await {
        // The site prefix only labels a failure; it names no palace or path.
        crate::engine::palace_not_found_tests::assert_listed_absence(
            &format!("[{site}] {message}"),
            &state.data_root,
            "ghost-palace",
            25,
        );
    }
}

/// Why (#9751): `open_handle` serves `memory.kg_all` and the other per-prompt
/// reads, so a missing palace must not cost a decoding walk of every palace.
/// What: 25 listable palaces plus an undecodable one; the answer is `NotFound`
/// with the bare message, no list and no "could not be listed".
/// Test: itself.
#[tokio::test]
async fn absent_palace_at_the_service_open_handle_is_bare_and_walks_nothing() {
    let (svc, state) = service();
    crate::engine::palace_not_found_tests::seed_listed_palaces(&state.data_root, 25);
    crate::engine::palace_not_found_tests::seed_unlistable_palace(&state.data_root);
    let message = match svc.open_handle("ghost-palace") {
        Err(ServiceError::NotFound(message)) => message,
        Err(other) => panic!("a missing palace must be NotFound, got {other:?}"),
        Ok(_) => panic!("a missing palace must not open"),
    };
    assert_eq!(message, "palace not found: ghost-palace");
}

/// Why (#9751 fail-open check): a listing that fails must leave the answer a
/// `NotFound` naming the id with no path, the list omitted — never a success,
/// never `Internal`.
/// Test: itself.
#[tokio::test]
async fn absent_palace_stays_not_found_at_the_service_when_listing_fails() {
    let (svc, state) = service();
    crate::engine::palace_not_found_tests::seed_listed_palaces(&state.data_root, 2);
    crate::engine::palace_not_found_tests::seed_unlistable_palace(&state.data_root);
    let open = match svc.dream_status_for_palace("ghost-palace").await {
        Err(ServiceError::NotFound(message)) => message,
        Err(other) => panic!("a missing palace must be NotFound, got {other:?}"),
        Ok(_) => panic!("a missing palace must not answer"),
    };
    crate::engine::palace_not_found_tests::assert_unlisted_absence(
        &open,
        &state.data_root,
        "ghost-palace",
    );
}

/// Why (#14581): a delete removes the palace's folder with all it holds, so
/// it is refused, `force` included, while other palaces lie inside.
/// Test: itself.
#[tokio::test]
async fn delete_palace_refuses_while_other_palaces_lie_inside() {
    let (svc, state) = service();
    svc.create_palace(palace_body("outer"), ActivitySource::Http)
        .await
        .expect("create");
    let inner = state.data_root.join("outer/inner/palace.json");
    std::fs::create_dir_all(inner.parent().expect("parent")).expect("mkdir");
    std::fs::write(&inner, b"{}").expect("write");
    for force in [false, true] {
        match svc.delete_palace("outer", force).await {
            Err(ServiceError::Conflict(m)) => assert!(m.contains("inner"), "{m}"),
            other => panic!("force={force}: expected Conflict, got {other:?}"),
        }
        assert!(inner.exists(), "force={force}");
    }
}

/// Why (#14581): a folder that cannot be listed may hold palaces.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn delete_palace_refuses_a_folder_it_cannot_list() {
    use std::os::unix::fs::PermissionsExt;
    let (svc, state) = service();
    svc.create_palace(palace_body("unlisted"), ActivitySource::Http)
        .await
        .expect("create");
    let dir = state.data_root.join("unlisted");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).expect("chmod");
    let readable = std::fs::read_dir(&dir).is_ok(); // root ignores the mode
    if !readable {
        let result = svc.delete_palace("unlisted", true).await;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        assert!(
            matches!(result, Err(ServiceError::Internal(_))),
            "{result:?}"
        );
        assert!(dir.join("palace.json").exists());
    }
}
