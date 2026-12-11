//! `LiveViews` with no `sqlite3` on `PATH` (#12717 PR1).
//!
//! This file holds one test on purpose: it empties `PATH`, which is process
//! state, and an integration test file is its own process.

mod live_views_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use live_views_support::{
    CaseStore, expand_json, golden, live, materialize, options, padded_root, serve_tree, sources,
};
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, ViewError, Views};
use trusty_architect::il::Json;

/// Why: the Tasks view reads `tasks.db` through `sqlite3` children; a host
/// without the binary must fail the request, never render an empty board.
/// What: the `main` Tasks case (its `tasks.db` built while `sqlite3` is
/// still reachable), then `PATH` emptied: `LiveViews::tasks` is a
/// `ViewError::Failed` naming the spawn failure, and `GET /api/viz/tasks`
/// answers 500 with the route table's error body.
/// Test: this one.
#[test]
fn live_views_tasks_without_sqlite3_is_a_500() {
    let tree_dir = tempfile::tempdir().expect("tempdir");
    let tree = serve_tree(tree_dir.path());
    let case = golden("tasks")
        .arr("cases")
        .iter()
        .find(|c| c.s("name") == "main")
        .cloned()
        .expect("main case");
    let (_keep, root) = padded_root();
    materialize(&root, case.get("files").expect("files"));
    let c = expand_json(case.get("call").expect("call"), &root);
    let mut src = sources(Path::new(&root));
    src.docs = Arc::new(CaseStore(c.get("store").cloned().unwrap_or(Json::Null)));
    src.architect_il = PathBuf::from(c.s("il_dir"));
    src.tasks_db = PathBuf::from(c.s("db"));
    src.repos_root = PathBuf::from(c.s("repos_root"));
    src.architect_root = PathBuf::from(c.s("architect_root"));
    assert!(src.tasks_db.is_file(), "tasks.db was not built");
    let empty = tempfile::tempdir().expect("empty PATH dir");
    // SAFETY: this test is the only one in its process and runs no other
    // thread that reads the environment while `PATH` changes.
    unsafe { std::env::set_var("PATH", empty.path()) };

    let opts = options(&tree, Vec::new(), PathBuf::from(c.s("inbox")));
    let views = live(&opts, src);
    match views.tasks(7) {
        Err(ViewError::Failed(m)) => assert!(m.contains("sqlite3 did not start"), "{m}"),
        other => panic!("expected a sqlite3 spawn failure, got {other:?}"),
    }
    let dash = Dashboard::new(opts, Arc::new(views)).expect("handler builds");
    let resp = dash.handle(
        DashRequest {
            method: "GET".into(),
            target: "/api/viz/tasks?days=7".into(),
            headers: vec![("Host".into(), "127.0.0.1:7890".into())],
        },
        Vec::new(),
    );
    assert_eq!(resp.status, 500);
    assert_eq!(
        String::from_utf8_lossy(&resp.body),
        r#"{"error": "internal error", "code": "internal"}"#
    );
}
