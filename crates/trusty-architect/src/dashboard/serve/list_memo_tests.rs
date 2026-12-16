//! `GET /api/items` through [`Dashboard::handle`] over the shared list read
//! (#13585): a repeated poll answers from the memo and parses no item file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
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

/// Views for the items route: `annotate_items` hands the list back unchanged.
struct ListViews;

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
        Ok(docs)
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
fn options(tree: &Path) -> ServeOptions {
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
fn items(tree: &Path, open: usize, closed: usize) {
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
    let dash = Dashboard::new(options(tmp.path()), Arc::new(ListViews)).expect("handler builds");
    let (first, loads) = get(&dash, "/api/items?view=decisions");
    assert_eq!(first.len(), 10, "the open decisions");
    assert_eq!(loads, 510, "the first poll parses every file");
    let (second, loads) = get(&dash, "/api/items?view=decisions");
    assert_eq!(second, first, "same docs");
    assert_eq!(loads, 0, "the second poll parses no file");
}
