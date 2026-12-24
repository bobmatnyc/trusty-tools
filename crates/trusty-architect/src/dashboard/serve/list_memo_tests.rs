//! `GET /api/items` through [`Dashboard::handle`] over the shared list read
//! (#13585): a repeated poll answers from the memo and parses no item file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::dashboard::serve::{
    Attachment, DashRequest, Dashboard, DiskSwr, Exchange, OwnRoute, PaneOutcome, ServeOptions,
    ViewError, Views,
};
use crate::dashboard::store::py::LOADS;
use crate::{FakeClock, SystemClock};

/// The origin port the handler is told it is served on.
const PORT: u16 = 7890;

/// Views for the items route: `annotate_items` hands the list back unchanged,
/// counts its calls (#13585: one call per body built) and fails on demand.
/// With `inputs`, each doc's `data.project` is the first input's text (`""`
/// when the file is missing), as the project mapping feeds it.
#[derive(Default)]
pub(super) struct ListViews {
    annotated: AtomicUsize,
    fail: AtomicBool,
    inputs: Vec<PathBuf>,
}

fn unused<T>() -> Result<T, ViewError> {
    Err(ViewError::Failed("not used by the list memo test".into()))
}

impl Views for ListViews {
    fn il(&self) -> Result<String, ViewError> {
        unused()
    }
    fn architect_ctx(&self, _: &Path, _: Option<&str>) -> Result<String, ViewError> {
        unused()
    }
    fn pane(&self, _: &str, _: Option<&str>) -> Result<PaneOutcome, ViewError> {
        unused()
    }
    fn fleet_il(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn projects(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn key_names(&self, _: bool) -> Result<String, ViewError> {
        unused()
    }
    fn cli_profiles(&self, _: bool) -> Result<Result<String, String>, ViewError> {
        unused()
    }
    fn build(&self, _: i64) -> Result<String, ViewError> {
        unused()
    }
    fn build_items(&self) -> Result<String, ViewError> {
        unused()
    }
    fn cancel_run(&self, _: &str, _: &str) -> (bool, String) {
        (false, "not used".into())
    }
    fn write_refusal(
        &self,
        _: &str,
        _: &str,
        _: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(u16, String, String)> {
        None
    }
    fn tasks_stream(&self, _: Option<f64>) -> Result<String, ViewError> {
        unused()
    }
    fn tasks(&self, _: i64) -> Result<String, ViewError> {
        unused()
    }
    fn viz(&self, _: &DiskSwr, _: i64) -> Result<String, ViewError> {
        unused()
    }
    fn annotate_items(&self, docs: String) -> Result<String, ViewError> {
        self.annotated.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(ViewError::Failed("annotate failed".into()));
        }
        let Some(mapping) = self.inputs.first() else {
            return Ok(docs);
        };
        let project = std::fs::read_to_string(mapping).unwrap_or_default();
        let mut list: Value = serde_json::from_str(&docs).expect("docs JSON");
        for d in list.as_array_mut().expect("a list") {
            d["data"]["project"] = Value::String(project.clone());
        }
        Ok(list.to_string())
    }
    fn annotate_inputs(&self) -> Option<Vec<PathBuf>> {
        Some(self.inputs.clone())
    }
    fn media_rows(&self, _: &[String]) -> Result<String, ViewError> {
        unused()
    }
    fn brief_rows(&self) -> Result<String, ViewError> {
        unused()
    }
    fn resolve_media(&self, _: &str, _: &[String]) -> Option<(PathBuf, String)> {
        None
    }
    fn archive_roots(&self, _: &str, _: &[String]) -> Vec<PathBuf> {
        Vec::new()
    }
    fn archive_media(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn doc_sync(&self, _: &Path, _: bool) -> Result<Option<String>, ViewError> {
        Ok(None)
    }
    fn attachment(&self, _: &str, _: &str) -> Result<Attachment, ViewError> {
        unused()
    }
    fn attach_max_bytes(&self) -> u64 {
        64
    }
    fn attach_upload(&self, _: &str, _: &str, _: &[u8], _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn check_updates(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn handle(&self, _: OwnRoute, _: &[String], ex: &mut dyn Exchange) -> std::io::Result<()> {
        ex.err(404, "not_found", "not used")
    }
}

/// The server's options over `tree` (only the store is read).
pub(super) fn options(tree: &Path) -> ServeOptions {
    let projects = vec![("architect".to_owned(), tree.to_path_buf())];
    let config = [("mode", "architect"), ("title", "Architect Dashboard")]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    ServeOptions {
        port: PORT,
        store_root: tree.join("store"),
        store_format: "dir".into(),
        schema_dir: tree.join("schemas"),
        page: tree.join("index.html"),
        live_page: tree.join("live.html"),
        static_dir: tree.to_path_buf(),
        vendor_dir: tree.join("vendor"),
        vendor_fallback: None,
        briefs: tree.join("briefs"),
        ledger: tree.join("ledger.jsonl"),
        nav_file: tree.join("nav.json"),
        inbox: tree.join("inbox"),
        config,
        projects: Arc::new(move || projects.clone()),
        tailnet_names: Vec::new(),
        owner_fallback: "the owner".into(),
        viz_cache_dir: None,
        media_ttl: Duration::from_secs(30),
        clock: Arc::new(SystemClock),
        claude_projects: tree.join("claude"),
        tmux: Arc::new(|| None),
        harness_clock: Arc::new(FakeClock::new(1_795_176_000.0)),
    }
}

/// `open` open decisions and `closed` closed ones under `<tree>/store/items`,
/// the directory's mtime set a minute back so a scan of it is settled.
pub(super) fn items(tree: &Path, open: usize, closed: usize) {
    let dir = tree.join("store/items");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let put = |id: String, status: &str| {
        let doc = json!({"version": 1, "kind": "question", "status": status, "title": id});
        std::fs::write(dir.join(format!("{id}.json")), doc.to_string()).expect("write doc");
    };
    for i in 0..open {
        put(format!("d{i:04}"), "open");
    }
    for i in 0..closed {
        put(format!("c{i:04}"), "done");
    }
    let past = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(&dir)
        .and_then(|f| f.set_modified(past))
        .expect("backdate dir");
}

/// One `GET` through the handler: the body's docs and the item files this
/// thread parsed while answering.
fn get(dash: &Dashboard, target: &str) -> (Vec<Value>, usize) {
    let req = DashRequest {
        method: "GET".into(),
        target: target.into(),
        headers: vec![("Host".into(), format!("127.0.0.1:{PORT}"))],
    };
    LOADS.with(|c| c.set(0));
    let resp = dash.handle(req, Vec::new());
    let loads = LOADS.with(std::cell::Cell::get);
    assert_eq!(resp.status, 200, "{target}: {:?}", resp.reason);
    let body: Value = serde_json::from_slice(&resp.body).expect("JSON body");
    let docs = body["docs"].as_array().cloned().expect("docs");
    (docs, loads)
}

#[test]
fn repeated_decisions_poll_parses_no_item_file() {
    // #13585: 10 open + 500 closed; the first poll scans, the second answers
    // from the memo (pre-fix it parsed all 510 files again).
    let tmp = tempfile::tempdir().expect("tmp");
    items(tmp.path(), 10, 500);
    let dash = Dashboard::new(options(tmp.path()), Arc::new(ListViews::default()))
        .expect("handler builds");
    let (first, loads) = get(&dash, "/api/items?view=decisions");
    assert_eq!(first.len(), 10, "the open decisions");
    assert_eq!(loads, 510, "the first poll parses every file");
    let (second, loads) = get(&dash, "/api/items?view=decisions");
    assert_eq!(second, first, "same docs");
    assert_eq!(loads, 0, "the second poll parses no file");
}

/// #13585: one request through the handler: status, ETag, body.
fn send(dash: &Dashboard, method: &str, target: &str, inm: Option<&str>, body: &str) -> Reply {
    let mut headers = vec![
        ("Host".to_owned(), format!("127.0.0.1:{PORT}")),
        ("Origin".to_owned(), format!("http://127.0.0.1:{PORT}")),
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Content-Length".to_owned(), body.len().to_string()),
    ];
    if let Some(tag) = inm {
        headers.push(("If-None-Match".into(), tag.into()));
    }
    let req = DashRequest {
        method: method.into(),
        target: target.into(),
        headers,
    };
    LOADS.with(|c| c.set(0));
    let resp = dash.handle(req, body.as_bytes().to_vec());
    let etag = resp
        .headers
        .iter()
        .find(|(k, _)| k == "ETag")
        .map(|(_, v)| v.clone());
    Reply {
        status: resp.status,
        etag,
        body: resp.body,
        loads: LOADS.with(std::cell::Cell::get),
    }
}

struct Reply {
    status: u16,
    etag: Option<String>,
    body: Vec<u8>,
    loads: usize,
}

/// A handler over `items(tree, 10, 500)` and its views.
fn rig(tree: &Path) -> (Dashboard, Arc<ListViews>) {
    rig_with(tree, ListViews::default())
}

/// [`rig`] over `views`.
fn rig_with(tree: &Path, views: ListViews) -> (Dashboard, Arc<ListViews>) {
    items(tree, 10, 500);
    let views = Arc::new(views);
    let dash = Dashboard::new(options(tree), views.clone()).expect("handler builds");
    (dash, views)
}

fn annotated(views: &ListViews) -> usize {
    views.annotated.load(Ordering::SeqCst)
}

/// Sets `<tree>/store/items`'s mtime a minute back: a scan of it is settled.
fn backdate_items(tree: &Path) {
    let past = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(tree.join("store/items"))
        .and_then(|f| f.set_modified(past))
        .expect("backdate dir");
}

const DECISIONS: &str = "/api/items?view=decisions";

#[test]
fn a_matching_etag_is_a_304_without_building_the_body() {
    // #13585: pre-fix the 304 came after the docs were copied, annotated,
    // serialised and hashed.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, views) = rig(tmp.path());
    let first = send(&dash, "GET", DECISIONS, None, "");
    assert_eq!(first.status, 200);
    let tag = first.etag.expect("an ETag");
    assert_eq!(annotated(&views), 1);
    let again = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(again.status, 304);
    assert_eq!(again.etag.as_deref(), Some(tag.as_str()));
    assert_eq!(again.loads, 0, "no item file read");
    assert_eq!(annotated(&views), 1, "no body built for the 304");
}

#[test]
fn repeated_history_polls_build_the_body_once() {
    // #13585: the history body covers every closed item; pre-fix each poll
    // rebuilt it.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, views) = rig(tmp.path());
    let first = send(&dash, "GET", "/api/items?view=history", None, "");
    assert_eq!(first.status, 200);
    let docs: Value = serde_json::from_slice(&first.body).expect("JSON");
    assert_eq!(docs["docs"].as_array().map(Vec::len), Some(500));
    let second = send(&dash, "GET", "/api/items?view=history", None, "");
    assert_eq!(second.status, 200);
    assert_eq!(second.body, first.body, "the memoised body");
    assert_eq!(second.etag, first.etag);
    assert_eq!((second.loads, annotated(&views)), (0, 1), "built once");
    // Another query is another body.
    send(&dash, "GET", "/api/items?view=history&limit=5", None, "");
    assert_eq!(annotated(&views), 2);
}

#[test]
fn a_dispatch_write_yields_a_fresh_etag() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, _) = rig(tmp.path());
    let tag = send(&dash, "GET", DECISIONS, None, "").etag.expect("ETag");
    let add = r#"{"data": {"kind": "question", "status": "open", "title": "new"}}"#;
    let added = send(&dash, "POST", "/api/items", None, add);
    assert_eq!(
        added.status,
        201,
        "{}",
        String::from_utf8_lossy(&added.body)
    );
    let after = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(after.status, 200, "the write moved the list");
    assert_ne!(after.etag.as_deref(), Some(tag.as_str()));
    let docs: Value = serde_json::from_slice(&after.body).expect("JSON");
    assert_eq!(docs["docs"].as_array().map(Vec::len), Some(11));
}

#[test]
fn a_changed_store_yields_a_fresh_etag() {
    // A hand edit this server did not make: the memo answers once (the
    // list memo's contract), its background re-scan moves the generation.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, views) = rig(tmp.path());
    let tag = send(&dash, "GET", DECISIONS, None, "").etag.expect("ETag");
    let doc = json!({"version": 1, "kind": "question", "status": "open", "title": "hand"});
    std::fs::write(tmp.path().join("store/items/d9999.json"), doc.to_string()).expect("write");
    let stale = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(stale.status, 304, "the memo answers until its re-scan ends");
    dash.state.store.memo().wait_idle();
    let after = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(after.status, 200);
    assert_ne!(after.etag.as_deref(), Some(tag.as_str()));
    assert_eq!(annotated(&views), 2, "rebuilt once for the new generation");
}

#[test]
fn a_failed_rebuild_never_answers_from_the_old_entry() {
    // Fail-open check (#13585): an annotate failure on a moved list keeps
    // no entry, so the old ETag never earns a 304.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, views) = rig(tmp.path());
    let tag = send(&dash, "GET", DECISIONS, None, "").etag.expect("ETag");
    let add = r#"{"data": {"kind": "question", "status": "open", "title": "new"}}"#;
    assert_eq!(send(&dash, "POST", "/api/items", None, add).status, 201);
    // Settled: the next scan keeps its list under a new generation, so the
    // old entry is reachable only by its generation check.
    backdate_items(tmp.path());
    views.fail.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        let failed = send(&dash, "GET", DECISIONS, Some(&tag), "");
        assert_eq!(failed.status, 500, "an error, never the old 304");
    }
    views.fail.store(false, Ordering::SeqCst);
    let after = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(after.status, 200);
    assert_ne!(after.etag.as_deref(), Some(tag.as_str()));
}

#[test]
fn an_unreadable_doc_never_answers_from_the_old_entry() {
    // Fail-open check (#13585): a request-path scan that cannot parse a doc
    // draws no generation, so the old entry cannot answer.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, _) = rig(tmp.path());
    let tag = send(&dash, "GET", DECISIONS, None, "").etag.expect("ETag");
    std::fs::write(tmp.path().join("store/items/d0000.json"), "{not json").expect("corrupt");
    // A refused write still invalidates (dispatch's `finally`).
    let refused = send(&dash, "DELETE", "/api/items/nosuch", None, "");
    assert_ne!(refused.status, 200);
    backdate_items(tmp.path());
    for _ in 0..2 {
        let failed = send(&dash, "GET", DECISIONS, Some(&tag), "");
        assert_ne!(failed.status, 304, "never the old 304");
        assert_ne!(failed.status, 200, "never the old body");
    }
}

#[test]
fn an_open_task_view_is_not_memoised() {
    // An open task's body carries clock-driven movement: built every time.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, views) = rig(tmp.path());
    let task = json!({"version": 1, "kind": "task", "status": "open", "title": "t"});
    let dir = tmp.path().join("store/items");
    std::fs::write(dir.join("T0001.json"), task.to_string()).expect("write task");
    backdate_items(tmp.path());
    let first = send(&dash, "GET", "/api/items?view=tasks", None, "");
    assert_eq!(first.status, 200);
    send(
        &dash,
        "GET",
        "/api/items?view=tasks",
        first.etag.as_deref(),
        "",
    );
    assert_eq!(annotated(&views), 2, "no memo for a view with an open task");
}

#[test]
fn an_aged_entry_is_rebuilt() {
    use super::view_memo::{Entry, ViewMemo};
    use crate::dashboard::store::py::LIST_MAX_AGE_NS;
    let memo = ViewMemo::default();
    let entry = Entry {
        generation: 7,
        built: 1_000,
        inputs: vec![None],
        etag: "\"e\"".into(),
        body: Arc::from(&b"{}"[..]),
    };
    memo.put("items?view=history".into(), entry);
    let at = |g, now| memo.get("items?view=history", g, &[None], now).is_some();
    assert!(at(7, 1_000 + LIST_MAX_AGE_NS - 1), "inside the age bound");
    assert!(!at(7, 1_000 + LIST_MAX_AGE_NS), "aged out");
    assert!(!at(8, 1_000), "another generation");
    memo.invalidate();
    assert!(!at(7, 1_000), "dropped by a write");
}

/// A fresh memo entry for generation 7 with a `len`-byte body.
fn sized(len: usize) -> super::view_memo::Entry {
    super::view_memo::Entry {
        generation: 7,
        built: 1_000,
        inputs: vec![None],
        etag: "\"e\"".into(),
        body: vec![0u8; len].into(),
    }
}

/// Whether `key` answers from `memo` for [`sized`]'s generation and inputs.
fn hit(memo: &super::view_memo::ViewMemo, key: &str) -> bool {
    memo.get(key, 7, &[None], 1_000).is_some()
}

#[test]
fn the_view_memo_never_holds_more_than_its_byte_cap() {
    // #13585: c58a66d33c capped entries only, so 64 bodies all stayed.
    let memo = super::view_memo::ViewMemo::with_max_bytes(100);
    for i in 0..40 {
        memo.put(format!("items?view=history&x={i}"), sized(30));
        assert!(memo.bytes() <= 100, "over the cap after insert {i}");
        assert!(
            hit(&memo, &format!("items?view=history&x={i}")),
            "insert {i} not kept"
        );
    }
}

#[test]
fn a_body_over_the_byte_cap_is_not_memoised() {
    let memo = super::view_memo::ViewMemo::with_max_bytes(100);
    memo.put("items?view=tasks".into(), sized(10));
    memo.put("items?view=history".into(), sized(101));
    // `api::list` sends the body it built whatever `put` keeps.
    assert!(
        !hit(&memo, "items?view=history"),
        "an oversize body is kept"
    );
    assert!(
        hit(&memo, "items?view=tasks"),
        "a refused insert evicts nothing"
    );
    assert_eq!(memo.bytes(), 10);
    // #13585: a refused insert is a miss, never the old body under the key.
    memo.put("items?view=tasks".into(), sized(101));
    assert!(
        !hit(&memo, "items?view=tasks"),
        "the old entry still answers"
    );
    assert_eq!(memo.bytes(), 0);
}

/// The decisions view's `data.project` values.
fn projects(reply: &Reply) -> Vec<Value> {
    let body: Value = serde_json::from_slice(&reply.body).expect("JSON");
    let docs = body["docs"].as_array().cloned().expect("docs");
    docs.iter().map(|d| d["data"]["project"].clone()).collect()
}

#[test]
fn a_project_mapping_change_is_seen_on_the_next_get() {
    // #13585 (ruling B): the mapping's stat keys the entry; pre-fix an old
    // body and its ETag answered for up to 30 s.
    let tmp = tempfile::tempdir().expect("tmp");
    let mapping = tmp.path().join("project-paths.json");
    std::fs::write(&mapping, "alpha").expect("mapping");
    let views = ListViews {
        inputs: vec![mapping.clone()],
        ..ListViews::default()
    };
    let (dash, _) = rig_with(tmp.path(), views);
    let first = send(&dash, "GET", DECISIONS, None, "");
    assert_eq!(projects(&first)[0], json!("alpha"));
    let tag = first.etag.expect("ETag");
    std::fs::write(&mapping, "beta-mapping").expect("remap");
    let after = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(after.status, 200, "no 304 under the old mapping's ETag");
    assert_eq!(projects(&after)[0], json!("beta-mapping"), "no old body");
    let plain = send(&dash, "GET", DECISIONS, None, "");
    assert_eq!(projects(&plain)[0], json!("beta-mapping"));
}

#[test]
fn a_missing_mapping_file_is_a_stable_key() {
    // #13585: absent on both GETs is a hit; appearing or disappearing misses.
    let tmp = tempfile::tempdir().expect("tmp");
    let mapping = tmp.path().join("project-paths.json");
    let views = ListViews {
        inputs: vec![mapping.clone()],
        ..ListViews::default()
    };
    let (dash, views) = rig_with(tmp.path(), views);
    let first = send(&dash, "GET", DECISIONS, None, "");
    assert_eq!(first.status, 200);
    let tag = first.etag.expect("ETag");
    let hit = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(
        (hit.status, annotated(&views)),
        (304, 1),
        "a missing file keys stably"
    );
    std::fs::write(&mapping, "alpha").expect("appear");
    let appeared = send(&dash, "GET", DECISIONS, Some(&tag), "");
    assert_eq!(appeared.status, 200);
    assert_eq!(projects(&appeared)[0], json!("alpha"));
    std::fs::remove_file(&mapping).expect("disappear");
    let gone = send(&dash, "GET", DECISIONS, None, "");
    assert_eq!(gone.status, 200);
    assert_eq!(projects(&gone)[0], json!(""));
    assert_eq!(annotated(&views), 3, "each change rebuilt once");
}

#[test]
fn colliding_queries_get_their_own_bodies() {
    // #13585: decoded `status=done&view=history` joined to one key for both
    // queries, so the second was served the first's empty body.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, _) = rig(tmp.path());
    let count = |r: &Reply| {
        let body: Value = serde_json::from_slice(&r.body).expect("JSON");
        body["docs"].as_array().map(Vec::len)
    };
    let one = send(
        &dash,
        "GET",
        "/api/items?status=done%26view%3Dhistory",
        None,
        "",
    );
    assert_eq!(
        (one.status, count(&one)),
        (200, Some(0)),
        "one status value"
    );
    let two = send(
        &dash,
        "GET",
        "/api/items?status=done&view=history",
        None,
        "",
    );
    assert_eq!(two.status, 200);
    assert_eq!(
        count(&two),
        Some(500),
        "the closed items, not the other body"
    );
    assert_ne!(two.etag, one.etag);
}

#[test]
fn repeated_keys_in_another_order_get_their_own_bodies() {
    // #13585: `first(status)` reads the first value, so value order matters;
    // the sorted pairs keyed both queries alike.
    let tmp = tempfile::tempdir().expect("tmp");
    let (dash, _) = rig(tmp.path());
    let statuses = |r: &Reply| -> Vec<Value> {
        let body: Value = serde_json::from_slice(&r.body).expect("JSON");
        let docs = body["docs"].as_array().cloned().expect("docs");
        docs.iter().map(|d| d["data"]["status"].clone()).collect()
    };
    let open = send(&dash, "GET", "/api/items?status=open&status=done", None, "");
    assert_eq!(open.status, 200);
    assert_eq!(
        statuses(&open),
        vec![json!("open"); 10],
        "first(status) is open"
    );
    let done = send(&dash, "GET", "/api/items?status=done&status=open", None, "");
    assert_eq!(done.status, 200);
    assert_eq!(
        statuses(&done),
        vec![json!("done"); 500],
        "first(status) is done"
    );
    // Each query still revalidates against its own ETag.
    for (target, r) in [
        ("/api/items?status=open&status=done", &open),
        ("/api/items?status=done&status=open", &done),
    ] {
        let again = send(&dash, "GET", target, r.etag.as_deref(), "");
        assert_eq!(
            (again.status, again.etag.as_deref()),
            (304, r.etag.as_deref()),
            "{target}"
        );
    }
}
