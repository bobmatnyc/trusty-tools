//! The dashboard's open file-descriptor count stays flat across repeated
//! reads, through the server and through the real readers (#12717 step 3).
//!
//! This file holds one test on purpose: an integration test file is its own
//! process, so no sibling test opens or closes descriptors while the count is
//! taken. The server is built the way `tests/dashboard_serve_parity.rs`
//! builds it: in-process [`Dashboard::handle`] (no socket) over a temp copy
//! of the synthetic `tests/fixtures/serve/tree`. The real readers run on the
//! synthetic `tests/fixtures/views` goldens, materialized the way
//! `tests/views_parity.rs` does it, `tasks.db` included. The production
//! items annotation (#12717 step 4) runs over the same store and `tasks.db`,
//! and so does the production `LiveViews` behind the handler (#12717 PR1).

mod live_views_support;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use trusty_architect::dashboard::serve::annotated::AnnotatingViews;
use trusty_architect::dashboard::serve::live_views::production_views;
use trusty_architect::dashboard::serve::{
    Attachment, DashRequest, Dashboard, DiskSwr, Exchange, OwnRoute, PaneOutcome, ServeOptions,
    ViewError, Views,
};
use trusty_architect::dashboard::views::{il, tasks, viz};
use trusty_architect::tasks::track::annotate::{BUCKET_S, Movement, MovementInputs};
use trusty_architect::tasks::track::event_store::EventStore;
use trusty_architect::{Clock, FakeClock, SystemClock};

/// The parity harness's harness clock (`NOW`).
const HARNESS_NOW: f64 = 4_070_908_860.0;
/// `tests/views_parity.rs`'s `NOW`, the clock the view goldens were recorded at.
const VIEWS_NOW: f64 = 1_764_700_000.25;
/// The origin port the handler is told it is served on.
const PORT: u16 = 7890;
/// Measured calls per phase.
const CALLS: usize = 100;
/// #12717: descriptors the count may grow by and still pass.
///
/// Each measured window opens after a warm-up call, so one-time lazy opens
/// (store directory handles, a first log sink) are already in the "before"
/// count. What remains is noise outside the code under test: a runtime that
/// opens a descriptor on its own schedule. Two covers that and still fails a
/// leak of one descriptor per call by a factor of fifty.
const TOLERANCE: usize = 2;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/serve")
        .join(name)
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("mkdir");
    for e in std::fs::read_dir(src).expect("read_dir") {
        let e = e.expect("entry");
        let to = dst.join(e.file_name());
        if e.file_type().expect("type").is_dir() {
            copy_tree(&e.path(), &to);
        } else {
            std::fs::copy(e.path(), &to).expect("copy");
        }
    }
}

/// Views for the routed phase; every other view is unreachable here.
struct FdViews;

fn unused<T>() -> Result<T, ViewError> {
    Err(ViewError::Failed("not used by the fd test".into()))
}

impl Views for FdViews {
    fn il(&self) -> Result<String, ViewError> {
        unused()
    }
    fn architect_ctx(&self, _: &Path, _: Option<&str>) -> Result<String, ViewError> {
        unused()
    }
    fn pane(&self, _: &str, _: Option<&str>) -> Result<PaneOutcome, ViewError> {
        unused()
    }
    fn fleet_il(&self, _sessions: &str) -> Result<String, ViewError> {
        Ok("{}".into())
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
        (false, "not used by the fd test".into())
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
        ex.err(404, "not_found", "not used by the fd test")
    }
}

/// The architect-mode server over a temp copy of the fixture tree.
fn start(dir: &Path) -> Dashboard {
    let tree = dir.join("tree");
    copy_tree(&fixture("tree"), &tree);
    Dashboard::new(options(&tree), Arc::new(FdViews)).expect("handler builds")
}

/// The server's options over the copied fixture tree `tree`.
fn options(tree: &Path) -> ServeOptions {
    let tree = tree.to_path_buf();
    let tpl = tree.join("templates/dashboard");
    let config = [
        ("mode", "architect"),
        ("title", "Architect Dashboard"),
        ("briefs_base", ""),
        ("storage_key", "architect-dashboard"),
        ("tailnet", ""),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let projects = vec![("architect".to_owned(), tree.clone())];
    ServeOptions {
        port: PORT,
        store_root: tree.join("store"),
        store_format: "dir".into(),
        schema_dir: tree.join("schemas/dashboard"),
        page: tpl.join("index.html"),
        live_page: tpl.join("live.html"),
        static_dir: tpl.clone(),
        vendor_dir: tpl.join("vendor"),
        vendor_fallback: None,
        briefs: tree.join("local/briefs"),
        ledger: tree.join("local/usage/ledger.jsonl"),
        nav_file: tree.join("local/il-dashboards.json"),
        inbox: tree.join("inbox"),
        config,
        projects: Arc::new(move || projects.clone()),
        tailnet_names: Vec::new(),
        owner_fallback: "the owner".into(),
        viz_cache_dir: None,
        media_ttl: Duration::from_secs(30),
        clock: Arc::new(SystemClock),
        claude_projects: tree.join("claude"),
        tmux: Arc::new(|| Some(["tm-alpha", "tm-gamma"].map(String::from).into())),
        harness_clock: Arc::new(FakeClock::new(HARNESS_NOW)),
    }
}

/// One `GET` through the handler; panics unless it answers 200.
fn get(dash: &Dashboard, target: &str) {
    let req = DashRequest {
        method: "GET".into(),
        target: target.into(),
        headers: vec![("Host".into(), format!("127.0.0.1:{PORT}"))],
    };
    let resp = dash.handle(req, Vec::new());
    assert_eq!(resp.status, 200, "{target}: {:?}", resp.reason);
}

/// One case of `tests/fixtures/views/golden_<view>.json`.
fn golden_case(view: &str, name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("tests/fixtures/views/golden_{view}.json"));
    let g: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("golden readable"))
        .expect("golden is JSON");
    g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("{view}: no case {name}"))
}

/// `tests/views_parity.rs`'s `expand`: the golden placeholders for `root`.
fn expand(s: &str, root: &str) -> String {
    s.replace("$ENCROOT", &root.replace(['/', '.'], "-"))
        .replace("$ROOT", root)
        .replace("{AR}", "ar")
}

/// Builds an SQLite database at `p` from `script` with the host `sqlite3`;
/// a missing `sqlite3` fails the test.
fn build_db(p: &Path, script: &str) {
    let mut child = std::process::Command::new("sqlite3")
        .arg(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("sqlite3 runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("script written");
    assert!(
        child.wait().expect("sqlite3 exits").success(),
        "fixture SQL"
    );
}

/// `tests/views_parity.rs`'s `materialize`, for the spec shapes the two
/// cases used here carry: text, `sql`, `symlink` and `dir`.
fn materialize(root: &str, files: &Value) {
    for (rel, spec) in files.as_object().expect("files") {
        let p = PathBuf::from(root).join(expand(rel, root));
        if spec.get("dir").is_some() {
            std::fs::create_dir_all(&p).expect("mkdir");
            continue;
        }
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        if let Some(text) = spec.as_str() {
            std::fs::write(&p, expand(text, root)).expect("write");
        } else if let Some(sql) = spec.get("sql").and_then(Value::as_str) {
            build_db(&p, &expand(sql, root));
        } else if let Some(t) = spec.get("symlink").and_then(Value::as_str) {
            std::os::unix::fs::symlink(expand(t, root), &p).expect("symlink");
        } else {
            panic!("{rel}: spec shape not handled here: {spec}");
        }
    }
}

/// A golden case's files under `root` and its `call`, placeholders expanded.
fn case_call(view: &str, name: &str, root: &Path) -> Value {
    let root = root.to_string_lossy();
    let case = golden_case(view, name);
    materialize(&root, &case["files"]);
    serde_json::from_str(&expand(&case["call"].to_string(), &root)).expect("call JSON")
}

/// The case's store: its documents per collection.
struct CaseStore(Value);

impl viz::DocStore for CaseStore {
    fn list_docs(&self, coll: &str) -> Result<Vec<Value>, String> {
        Ok(self.0[coll].as_array().cloned().unwrap_or_default())
    }
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str()
        .unwrap_or_else(|| panic!("{k}: not a string"))
        .to_owned()
}

/// #12717: a clock one messages bucket later at every reading, so each
/// annotate call misses the per-bucket cache and runs the `sqlite3` scan.
struct Stepping(Mutex<f64>);

impl Clock for Stepping {
    fn now_unix(&self) -> f64 {
        let mut t = self.0.lock().expect("clock");
        *t += BUCKET_S as f64;
        *t
    }
    fn sleep(&self, _: Duration) {}
}

/// This process's open descriptors. Fails, never skips, when unreadable.
fn open_fds() -> usize {
    let dir = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    // The listing's own descriptor is counted in both samples alike.
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {dir} to count descriptors: {e}"))
        .count()
}

/// Runs `call` once to warm up, then [`CALLS`] times, and fails when the
/// open descriptor count grew by more than [`TOLERANCE`].
fn assert_flat(phase: &str, mut call: impl FnMut()) {
    call();
    let before = open_fds();
    for _ in 0..CALLS {
        call();
    }
    let after = open_fds();
    assert!(
        after <= before + TOLERANCE,
        "{phase}: open descriptors grew from {before} to {after} over {CALLS} calls \
         (tolerance {TOLERANCE})"
    );
}

/// Why: the dashboard answers every Live poll; a descriptor it fails to
/// close on one request exhausts the process limit after hours of polling
/// (#12717). The one per-query child process is the read-only `sqlite3` that
/// `tasks_db::query` spawns, reached through `tasks::build` (`/api/viz/tasks`).
/// What: four measured phases, each a warm-up call then [`CALLS`] calls
/// held to [`TOLERANCE`]: `GET /api/items` through [`Dashboard::handle`];
/// the real `il::fleet_il` over the `fleet-cards` golden; the real
/// `tasks::build` over the `main` golden's `tasks.db`, one `sqlite3` child
/// per query; and the production [`AnnotatingViews::annotate_items`] (#12717
/// step 4) over the server's store and that `tasks.db`, one messages scan per
/// call; and (#12717 PR1) `GET /api/viz/tasks` through a [`Dashboard`] over
/// [`production_views`] on that `tasks.db`. `/api/fleet` is not in the routed phase: its cache holds a
/// snapshot for 4 s on the wall clock, so repeat calls would not rebuild;
/// the `fleet_il` phase drives the real fleet builder instead.
/// Test: `dashboard_serve_fd_count_stays_flat`.
#[test]
fn dashboard_serve_fd_count_stays_flat() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dash = start(dir.path());
    assert_flat("GET /api/items", || get(&dash, "/api/items"));

    // #12717: the real IL fleet builder, uncached.
    let il_dir = tempfile::tempdir().expect("tempdir");
    let il_root = std::fs::canonicalize(il_dir.path()).expect("canonical root");
    let c = case_call("il", "fleet-cards", &il_root);
    let inp = il::IlInputs {
        projects: c["projects"]
            .as_object()
            .expect("projects")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().expect("root").to_owned()))
            .collect(),
        schedule: s(&c, "schedule"),
        architect_il: Some(s(&c, "architect_il")),
        architect_session: il::architect_session(&|_| None),
    };
    let names = c["names"].to_string();
    assert_flat("il::fleet_il", || {
        il::fleet_il(&inp, VIEWS_NOW, &names).expect("fleet_il answers");
    });

    // #12717: the real tasks reader; each query is one `sqlite3 -readonly` child.
    let tasks_dir = tempfile::tempdir().expect("tempdir");
    let tasks_root = std::fs::canonicalize(tasks_dir.path()).expect("canonical root");
    let c = case_call("tasks", "main", &tasks_root);
    let inp = tasks::TasksInputs {
        store: Arc::new(CaseStore(c["store"].clone())),
        il_dir: PathBuf::from(s(&c, "il_dir")),
        inbox: PathBuf::from(s(&c, "inbox")),
        db: PathBuf::from(s(&c, "db")),
        repos_root: PathBuf::from(s(&c, "repos_root")),
        architect_root: s(&c, "architect_root"),
    };
    assert!(inp.db.is_file(), "tasks.db was not built");
    let days = c["days"].as_i64().expect("days");
    assert_flat("tasks::build", || {
        tasks::build(&inp, VIEWS_NOW, days).expect("tasks::build answers");
    });

    // #12717: the production items annotation: the store-backed step read on
    // the server's store and the read-only `sqlite3` messages scan over the
    // same `tasks.db`, one scan per call.
    let mut opts = options(&dir.path().join("tree"));
    opts.clock = Arc::new(Stepping(Mutex::new(VIEWS_NOW)));
    let movement = Movement::new(
        EventStore::new(&inp.inbox, Box::new(Vec::new), Box::new(|| VIEWS_NOW)),
        MovementInputs {
            events_db: inp.db.clone(),
            shares: Box::new(BTreeMap::new),
            names: Box::new(BTreeMap::new),
            on_adjust: None,
        },
        Box::new(|| VIEWS_NOW),
    );
    let views = AnnotatingViews::open(
        Arc::new(FdViews),
        &opts,
        inp.db.clone(),
        movement,
        tasks_root.join("mpm"),
    )
    .expect("the store opens");
    let items = r#"[{"id": "T01", "version": 1, "data": {"kind": "task", "status": "open", "title": "synthetic task"}}]"#;
    assert_flat("AnnotatingViews::annotate_items", || {
        views
            .annotate_items(items.to_owned())
            .expect("annotate_items answers");
    });

    // #12717 PR1: the production views behind the handler, over the same
    // `tasks.db`; each request runs the Tasks view's `sqlite3` children.
    let mut src = live_views_support::sources(&tasks_root);
    src.docs = Arc::new(CaseStore(c["store"].clone()));
    src.architect_il = inp.il_dir.clone();
    src.tasks_db = inp.db.clone();
    src.repos_root = inp.repos_root.clone();
    src.architect_root = PathBuf::from(&inp.architect_root);
    let mut live_opts = options(&dir.path().join("tree"));
    live_opts.inbox = inp.inbox.clone();
    let live = production_views(&live_opts, src).expect("production views build");
    let live_dash = Dashboard::new(live_opts, live).expect("handler builds");
    assert_flat("LiveViews GET /api/viz/tasks", || {
        get(&live_dash, &format!("/api/viz/tasks?days={days}"));
    });
}
