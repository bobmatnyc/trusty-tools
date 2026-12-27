//! #13235: every drawer removal leaves a memory-side audit record.
//!
//! Why: a `memory_forget` that answered `ok` left nothing in trusty-memory that
//! named the drawer, the time, the cause and the caller, so a removal could not
//! be traced without the client's own logs.
//! What: removes drawers through the MCP tool and the HTTP/UDS service path,
//! reads each record back through the `palace deletions` report, and blocks
//! the journal to show that a removal without its record removes nothing. `use super::*` inherits the parent test module's `test_state`.
//! Test: this IS the test module.

use super::*;
use crate::commands::palace_deletions::deletions_report;
use crate::engine::PalaceRegistry;
use crate::engine::maintenance_log::journal_path;
use crate::engine::palace::Palace;

/// The on-disk palace `name`, as the `palace deletions` command resolves it.
fn palace_on_disk(state: &AppState, name: &str) -> Palace {
    PalaceRegistry::list_palaces(&state.data_root)
        .expect("list palaces")
        .into_iter()
        .find(|p| p.id.0 == name)
        .unwrap_or_else(|| panic!("palace {name} is not on disk"))
}

/// Create `palace` and remember one drawer holding `text`; returns its id.
async fn remember_one(state: &AppState, palace: &str, text: &str) -> String {
    dispatch_tool(state, "palace_create", json!({ "name": palace }))
        .await
        .expect("palace_create");
    let remembered = dispatch_tool(
        state,
        "memory_remember",
        json!({ "palace": palace, "text": text, "force": true }),
    )
    .await
    .expect("memory_remember");
    remembered["drawer_id"]
        .as_str()
        .expect("drawer_id")
        .to_string()
}

/// The JSON records `palace deletions --drawer <id> --json` prints.
fn records_for(state: &AppState, palace: &str, drawer_id: &str) -> Vec<serde_json::Value> {
    let on_disk = palace_on_disk(state, palace);
    let id = Uuid::parse_str(drawer_id).expect("drawer id is a UUID");
    let report = deletions_report(palace, &on_disk, Some(id), 50, true).expect("report");
    let parsed: serde_json::Value = serde_json::from_str(&report).expect("report is JSON");
    parsed.as_array().expect("a JSON array").clone()
}

/// Why (#13235): the record must hold the drawer id, palace, time, cause and
/// caller, and must be readable back through the CLI without the client's log.
/// What: forgets a drawer over `memory_forget`, then reads its record through
/// the `palace deletions` report in JSON and text form. No drawer content may
/// appear in it.
/// Test: itself. On origin/main the record carries no `caller`, so the
/// `caller` assertion fails.
#[tokio::test]
async fn memory_forget_writes_an_audit_record_the_deletions_report_reads_back() {
    let (state, _tmp) = test_state();
    let palace = "forgetaudit";
    let marker = "zqxjforgetaudit";
    let drawer_id = remember_one(
        &state,
        palace,
        &format!("{marker} rollback runbook for the staging deployment window"),
    )
    .await;

    let forgotten = dispatch_tool(
        &state,
        "memory_forget",
        json!({ "palace": palace, "drawer_id": drawer_id }),
    )
    .await
    .expect("memory_forget");
    assert_eq!(forgotten["status"], "deleted", "{forgotten}");

    let records = records_for(&state, palace, &drawer_id);
    assert_eq!(records.len(), 1, "{records:?}");
    let rec = &records[0];
    assert_eq!(rec["drawer_id"], drawer_id.as_str(), "{rec}");
    assert_eq!(rec["palace"], palace, "{rec}");
    assert_eq!(rec["reason"], "user_forget", "{rec}");
    assert_eq!(
        rec["caller"], "mcp",
        "the record must name its caller: {rec}"
    );
    assert!(
        rec["at"].as_str().is_some_and(|at| !at.is_empty()),
        "the record must carry its time: {rec}"
    );
    assert!(rec.get("drawer").is_none(), "no content copy: {rec}");
    assert!(!rec.to_string().contains(marker), "content leaked: {rec}");

    let on_disk = palace_on_disk(&state, palace);
    let id = Uuid::parse_str(&drawer_id).expect("uuid");
    let text = deletions_report(palace, &on_disk, Some(id), 50, false).expect("text report");
    assert!(
        text.contains(&format!("user_forget drawer={drawer_id} caller=mcp")),
        "{text}"
    );
}

/// Why (#13235): the HTTP/UDS `memory.drawer_delete` route (which `palace
/// reclaim --apply` also calls) is a second user removal path; its record must
/// name that route, not the MCP tool.
/// What: deletes a drawer through `MemoryService::delete_drawer` with the HTTP
/// source and reads the record back.
/// Test: itself.
#[tokio::test]
async fn http_drawer_delete_records_the_http_caller() {
    let (state, _tmp) = test_state();
    let palace = "forgetaudithttp";
    let drawer_id = remember_one(
        &state,
        palace,
        "zqxjhttpaudit rollback runbook for the staging deployment window",
    )
    .await;

    crate::service::MemoryService::new(state.clone())
        .delete_drawer(palace, &drawer_id, crate::ActivitySource::Http)
        .await
        .expect("delete_drawer");

    let records = records_for(&state, palace, &drawer_id);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["reason"], "user_forget", "{records:?}");
    assert_eq!(records[0]["caller"], "http", "{records:?}");
}

/// Doc ids the BM25 corpus returns for `token`, polled until `expect_hits`
/// holds or ~5 s pass. The index side of the lane is asynchronous (#231).
async fn lexical_hits(
    lane: &crate::bm25_lane::Bm25Lane,
    palace: &str,
    token: &str,
    expect_hits: bool,
) -> Vec<String> {
    let mut last = Vec::new();
    for _ in 0..100 {
        last = lane
            .search(palace, token, 10)
            .await
            .expect("bm25 search")
            .into_iter()
            .map(|h| h.doc_id)
            .collect();
        if last.is_empty() != expect_hits {
            return last;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    last
}

/// Why (#14232): `tm memory import --refresh` forgets a drawer and then writes
/// its replacement. On an error it writes nothing and says that nothing
/// changed, so an error for a lost record must not have removed the drawer.
/// What: a directory where the journal file belongs makes every append fail;
/// `memory_forget` must answer an error that says nothing was removed, and the
/// drawer must stay in the palace and in the BM25 corpus. After the repair, the
/// same forget and the write leave exactly one drawer: the replacement.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forget_with_a_blocked_journal_removes_nothing() {
    let (state, _tmp) = test_state();
    let lane = crate::bm25_lane::Bm25Lane::with_limits(state.data_root.clone(), 3, None);
    let state = state.with_bm25_lane(std::sync::Arc::clone(&lane));
    let palace = "forgetauditblocked";
    let token = "zqxjblockedaudit";
    let text = format!("{token} rollback runbook for the staging deployment window");
    let drawer_id = remember_one(&state, palace, &text).await;
    // The lane must be live first, or the post-forget check proves nothing.
    let before = lexical_hits(&lane, palace, token, true).await;
    assert!(
        before.contains(&drawer_id),
        "precondition: the drawer is in the BM25 corpus: {before:?}"
    );
    let ids_in_palace = || -> Vec<String> {
        let id = PalaceId::new(palace);
        let handle = state.registry.open_palace(&state.data_root, &id);
        let drawers = handle.expect("open").drawers.read().clone();
        drawers.iter().map(|d| d.id.to_string()).collect()
    };
    let journal = journal_path(&palace_on_disk(&state, palace).data_dir);
    std::fs::create_dir_all(&journal).expect("block the journal");

    let forget = json!({ "palace": palace, "drawer_id": drawer_id });
    let err = dispatch_tool(&state, "memory_forget", forget.clone())
        .await
        .expect_err("a removal without its audit record must not report success");
    let msg = format!("{err:#}");
    assert_eq!(ids_in_palace(), vec![drawer_id.clone()], "{msg}");
    for needle in ["nothing was removed", drawer_id.as_str(), "caller mcp"] {
        assert!(msg.contains(needle), "missing {needle}: {msg}");
    }
    let after = lexical_hits(&lane, palace, token, true).await;
    assert!(after.contains(&drawer_id), "still searchable: {after:?}");

    std::fs::remove_dir(&journal).expect("repair the journal");
    let retried = dispatch_tool(&state, "memory_forget", forget).await;
    assert_eq!(retried.expect("retry")["status"], "deleted");
    let text = format!("{token} rollback runbook, now with two approvals");
    let write = json!({ "palace": palace, "text": text, "force": true });
    let written = dispatch_tool(&state, "memory_remember", write).await;
    let written = written.expect("the replacement");
    assert_eq!(json!(ids_in_palace()), json!([written["drawer_id"]]));
    lane.shutdown().await;
}

/// Why (#14232): code `-32008` says "removed, record lost". A removal that a
/// blocked journal refused removed nothing, so it must not carry that code.
/// What: forgets a drawer over the raw JSON-RPC dispatcher with the journal
/// blocked; the error is a plain `-32603` that says nothing was removed.
/// Test: itself.
#[tokio::test]
async fn memory_forget_over_rpc_answers_a_plain_error_for_a_blocked_journal() {
    use crate::transport::rpc::{JsonRpcRequest, dispatch};
    let (state, _tmp) = test_state();
    let palace = "forgetauditrpc";
    let drawer_id = remember_one(
        &state,
        palace,
        "zqxjrpcaudit rollback runbook for the staging deployment window",
    )
    .await;
    let on_disk = palace_on_disk(&state, palace);
    std::fs::create_dir_all(journal_path(&on_disk.data_dir)).expect("block the journal");

    let req = JsonRpcRequest {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: "memory_forget".to_string(),
        params: Some(json!({ "palace": palace, "drawer_id": drawer_id })),
    };
    let err = dispatch(&state, req).await.error.expect("an error frame");
    assert_eq!(err.code, -32603, "{}", err.message);
    assert!(
        err.message.contains("nothing was removed"),
        "{}",
        err.message
    );
    assert!(err.message.contains(&drawer_id), "{}", err.message);
}
