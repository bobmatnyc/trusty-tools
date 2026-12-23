//! Parity of the production `LiveViews` (#12717 PR1) against the frozen
//! Python's view goldens, plus its failure paths.
//!
//! Each case of `tests/fixtures/views/golden_{il,projects,tasks,viz}.json`
//! is materialized under a padded temp root as `tests/views_parity.rs` does;
//! a `LiveViews` over that case's inputs (and a copy of the serve fixture
//! tree for its store) answers through the [`Views`] seam, and the text must
//! equal the recorded `expect`; a recorded `raised` must be the 500 the
//! server answers, carrying the same exception text. The viz answer goes
//! through the server's `DiskSwr`, so its `meta` block (cache age) is cut
//! before the compare, and a raising viz case is held to a 500 only. The
//! same cases run a second time with each case's store written to disk and
//! read through the production `StoreDocs` reader.

mod live_views_support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use live_views_support::{
    CaseStore, disk_docs, expand_json, golden, lifecycle, live, materialize, num, options,
    padded_root, pairs, projects_tmux, registry, serve_tree, session, shrink, sources,
};
use trusty_architect::dashboard::serve::live_views::{LiveError, production};
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, DiskSwr, ViewError, Views};
use trusty_architect::il::Json;

/// One case's answer through `LiveViews`, or `None` when the case does not
/// map onto a `Views` call. With `disk`, the case's store is written under
/// it and read through the production reader ([`disk_docs`]).
fn answer(
    view: &str,
    c: &Json,
    root: &Path,
    tree: &Path,
    disk: Option<&Path>,
) -> Option<Result<String, ViewError>> {
    let mut src = sources(root);
    let mut inbox = root.join("inbox");
    let mut projects = Vec::new();
    match view {
        "il" => {
            src.il_schedule = PathBuf::from(c.s("schedule"));
            src.architect_il = PathBuf::from(c.get("architect_il")?.as_str()?);
            src.architect_session = session(c);
            projects = pairs(c.get("projects"));
        }
        "projects" => {
            let (reg, lc, tmux) = (registry(c), lifecycle(c), projects_tmux(c));
            src.registry = Arc::new(move || reg.clone());
            src.lifecycle = Arc::new(move || Ok(lc.clone()));
            src.projects_tmux = Arc::new(move |_: &[&str]| tmux.clone());
            src.home = c.s("home").to_owned();
            projects = pairs(c.get("allow"));
        }
        "tasks" if matches!(c.s("kind"), "build" | "stream") => {
            src.docs = Arc::new(CaseStore(c.get("store").cloned().unwrap_or(Json::Null)));
            src.architect_il = PathBuf::from(c.s("il_dir"));
            src.tasks_db = PathBuf::from(c.s("db"));
            src.repos_root = PathBuf::from(c.s("repos_root"));
            src.architect_root = PathBuf::from(c.s("architect_root"));
            if let Some(i) = c.get("inbox").and_then(Json::as_str) {
                inbox = PathBuf::from(i);
            }
        }
        "viz" if c.s("kind") == "build" => {
            src.docs = Arc::new(CaseStore(c.get("store").cloned().unwrap_or(Json::Null)));
            src.token_file = PathBuf::from(c.s("token_file"));
            src.il_schedule = PathBuf::from(c.s("schedule"));
            src.architect_il = PathBuf::from(c.get("architect_il")?.as_str()?);
            src.architect_session = session(c);
            src.repos_root = PathBuf::from(c.s("projects_root"));
            let reg = registry(c);
            src.registry = Arc::new(move || reg.clone());
            projects = pairs(c.get("projects"));
        }
        _ => return None,
    }
    let mut opts = options(tree, projects, inbox);
    // #12717: PR1 critic round, the store as files through `StoreDocs`.
    if let Some(dir) = disk {
        let (store_root, docs) = disk_docs(dir, c.get("store").unwrap_or(&Json::Null));
        opts.store_root = store_root;
        src.docs = docs;
    }
    let views = live(&opts, src);
    Some(match view {
        "il" => match c.get("names") {
            Some(names) => views.fleet_il(&names.dump()),
            None => views.il(),
        },
        "projects" => views.projects(
            &c.get("sess_ids")
                .map_or_else(|| "{}".to_owned(), Json::dump),
        ),
        "tasks" if c.s("kind") == "stream" => {
            let since = c.get("since").filter(|s| !matches!(s, Json::Null));
            views.tasks_stream(since.map(|s| num(Some(s))))
        }
        "tasks" => views.tasks(c.i("days").unwrap_or(7)),
        _ => views.viz(&DiskSwr::new(None), c.i("days").unwrap_or(7)),
    })
}

/// The viz payload without the `meta` block `DiskSwr` appends.
fn cut_meta(text: &str) -> String {
    match text.rfind(", \"meta\": {") {
        Some(i) => format!("{}}}", &text[..i]),
        None => text.to_owned(),
    }
}

/// Every applicable golden case through `LiveViews`, its store read by the
/// production reader from files when `disk`, else by [`CaseStore`];
/// answers the cases run per view and one line per differing case.
fn run_goldens(disk: bool) -> (BTreeMap<&'static str, usize>, Vec<String>) {
    let tree_dir = tempfile::tempdir().expect("tempdir");
    let tree = serve_tree(tree_dir.path());
    let mut failed = Vec::new();
    let mut ran = BTreeMap::new();
    for view in ["il", "projects", "tasks", "viz"] {
        for case in golden(view).arr("cases") {
            let name = case.s("name");
            let (_keep, root) = padded_root();
            materialize(&root, case.get("files").expect("files"));
            let call = expand_json(case.get("call").expect("call"), &root);
            let store_dir = tempfile::tempdir().expect("store tempdir");
            let on_disk = disk.then(|| store_dir.path());
            let Some(got) = answer(view, &call, Path::new(&root), &tree, on_disk) else {
                continue;
            };
            *ran.entry(view).or_insert(0) += 1;
            let want = case.get("expect").expect("expect");
            let ok = match (&got, want.get("raised")) {
                (Err(ViewError::Failed(_)), Some(_)) if view == "viz" => true,
                (Err(ViewError::Failed(m)), Some(r)) => {
                    shrink(m, &root) == r.as_str().unwrap_or_default()
                }
                (Ok(text), None) => {
                    let text = if view == "viz" {
                        cut_meta(text)
                    } else {
                        text.clone()
                    };
                    Some(shrink(&text, &root).as_str()) == want.as_str()
                }
                _ => false,
            };
            if !ok {
                failed.push(format!(
                    "{view}/{name}:\n  got  {got:?}\n  want {}",
                    want.dump()
                ));
            }
        }
    }
    (ran, failed)
}

/// Why: `LiveViews` is the production path; its answers must be the
/// recorded Python bytes, not merely the same view function's (#12717).
/// What: every applicable il, projects, tasks (build and stream) and viz
/// case; `raised` cases must come back as `ViewError::Failed` with the
/// exception's text (viz: any `Failed`).
/// Test: this one.
#[test]
fn live_views_match_the_view_goldens() {
    let (ran, failed) = run_goldens(false);
    let total: usize = ran.values().sum();
    assert!(total >= 30, "only {total} cases ran: {ran:?}");
    assert!(
        failed.is_empty(),
        "{} case(s) differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Why: AC1 holds the production reader to the goldens; [`CaseStore`]
/// bypasses it (#12717 PR1 critic round).
/// What: the same cases and the same whole-answer compare as
/// [`live_views_match_the_view_goldens`], each case's store written as
/// `dir` store files and read by the `StoreDocs` that
/// `LiveSources::from_checkout` builds (`PyStore` to `pyval::dumps` to
/// `serde_json`); every tasks build and stream case and every viz build
/// case must run. The il and projects cases read no store.
/// Test: this one.
#[test]
fn live_views_match_the_view_goldens_through_the_on_disk_store() {
    let (ran, failed) = run_goldens(true);
    let n = |v: &str| ran.get(v).copied().unwrap_or(0);
    assert!(
        n("tasks") >= 16 && n("viz") >= 8,
        "too few store cases ran: {ran:?}"
    );
    assert!(
        failed.is_empty(),
        "{} case(s) differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Why: a reader failure must reach the client as the 500, never as a
/// partly built view (#12717).
/// What: the `corrupt-database` Tasks case through [`Dashboard::handle`]:
/// `GET /api/viz/tasks` answers 500 with exactly the route table's error body.
/// Test: this one.
#[test]
fn live_views_reader_failure_is_a_500_with_no_partial_body() {
    let tree_dir = tempfile::tempdir().expect("tempdir");
    let tree = serve_tree(tree_dir.path());
    let case = golden("tasks")
        .arr("cases")
        .iter()
        .find(|c| c.s("name") == "corrupt-database")
        .cloned()
        .expect("corrupt-database case");
    let (_keep, root) = padded_root();
    materialize(&root, case.get("files").expect("files"));
    let c = expand_json(case.get("call").expect("call"), &root);
    let mut src = sources(Path::new(&root));
    src.docs = Arc::new(CaseStore(c.get("store").cloned().unwrap_or(Json::Null)));
    src.architect_il = PathBuf::from(c.s("il_dir"));
    src.tasks_db = PathBuf::from(c.s("db"));
    src.repos_root = PathBuf::from(c.s("repos_root"));
    src.architect_root = PathBuf::from(c.s("architect_root"));
    let opts = options(&tree, Vec::new(), PathBuf::from(c.s("inbox")));
    let views: Arc<dyn Views> = Arc::new(live(&opts, src));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    let resp = dash.handle(
        DashRequest {
            method: "GET".into(),
            target: "/api/viz/tasks?days=7".into(),
            headers: vec![("Host".into(), "127.0.0.1:7890".into())],
        },
        Vec::new(),
    );
    assert_eq!(
        resp.status,
        500,
        "{:?}",
        String::from_utf8_lossy(&resp.body)
    );
    assert_eq!(
        String::from_utf8_lossy(&resp.body),
        r#"{"error": "internal error", "code": "internal"}"#
    );
}

/// Why: the console must not mount a dashboard over a store that is not there.
/// What: [`production`] with a missing store root is
/// [`LiveError::MissingStoreRoot`], before any config or store is read.
/// Test: this one.
#[test]
fn production_refuses_a_missing_store_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("no-store");
    match production(dir.path(), &missing, 7890) {
        Err(LiveError::MissingStoreRoot(p)) => assert_eq!(p, missing),
        Err(e) => panic!("wrong error: {e}"),
        Ok(_) => panic!("a missing store root built a dashboard"),
    }
}
