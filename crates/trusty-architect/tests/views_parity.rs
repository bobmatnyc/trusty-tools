//! Parity of the ported dashboard views against the frozen Python (#12299).
//!
//! Why: the views replace `dashboard_il.py`, `dashboard_archctx.py`,
//! `dashboard_alerts.py`, `dashboard_projects.py` (slice 1),
//! `dashboard_viz.py`, `dashboard_tasks.py` and `factory_tasks.window_pct`
//! (slice 2), `dashboard_pane.py`, `dashboard_pane_tail.py` and
//! `dashboard_tasks.activity` (slice 3), `brief_views.py` and
//! `dashboard_media.py` (slice 4), `dashboard_feed.py` and `board_feed.py`
//! (slice 5, #12299); the server sends their JSON text as is,
//! so the text must match byte for byte.
//! What: each case of `tests/fixtures/views/golden_<view>.json` (recorded by
//! `gen.py` from the freeze) is written into a fresh temp root, the Rust view
//! runs with the same fakes (clock, tmux, registry, lifecycle, home, store,
//! cache; `tasks.db` is built from the case's SQL), and its
//! answer (with the root written `$ROOT`) must equal the recorded `expect`;
//! a recorded `raised` must be the same `ViewsError`. Each case also proves
//! the view wrote nothing: the tree's paths, sizes, modes and mtimes are
//! unchanged (a media `store` case writes, and records what it left).
//! Test: this file.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trusty_architect::dashboard::views::ViewsError;
use trusty_architect::dashboard::views::{
    activity, alerts, archctx, board, board_gh, briefs, feed, feed_store, il, media, media_ids,
    pane, pane_tail, projects, tasks, viz,
};
use trusty_architect::il::Json;
use trusty_architect::lifecycle::Row;

const NOW: f64 = 1_764_700_000.25;
const ROOT_LEN: usize = 80;

fn golden(view: &str) -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("tests/fixtures/views/golden_{view}.json"));
    let text = std::fs::read_to_string(&p).expect("golden readable");
    Json::parse(&text).expect("golden is JSON")
}

/// Claude Code's directory name for `root`: every character outside `[A-Za-z0-9]` as `-`.
// #12910: `_` too, as `viz_dirs::enc`; for a root without `_` this is the
// `/`-and-`.` form `gen.py` recorded `$ENCROOT` with.
fn enc(root: &str) -> String {
    root.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn expand(s: &str, root: &str) -> String {
    s.replace("$ENCROOT", &enc(root))
        .replace("$ROOT", root)
        .replace("{AR}", "ar")
}

fn shrink(s: &str, root: &str) -> String {
    s.replace(root, "$ROOT")
        .replace(&enc(root), "$ENCROOT")
        .replace("ar-T", "{AR}-T")
}

fn materialize(root: &str, files: &Json) {
    for (rel, spec) in files.entries() {
        let p = PathBuf::from(root).join(expand(rel, root));
        if spec.get("dir").is_some() {
            std::fs::create_dir_all(&p).expect("mkdir");
            continue;
        }
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        if let Some(sql) = spec.get("sql").and_then(Json::as_str) {
            build_db(&p, &expand(sql, root));
            continue;
        }
        if let Some(t) = spec.get("symlink").and_then(Json::as_str) {
            std::os::unix::fs::symlink(expand(t, root), &p).expect("symlink");
            continue;
        }
        let count = |s: &Json| {
            s.i("count")
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0)
        };
        let data: Vec<u8> = match spec {
            Json::Str(s) => expand(s, root).into_bytes(),
            s if s.get("seq").is_some() => (0..count(s))
                .map(|i| s.s("seq").replace("{i}", &format!("{i:05}")))
                .collect::<String>()
                .into_bytes(),
            s if s.get("hex").is_some() => (0..s.s("hex").len() / 2)
                .map(|i| u8::from_str_radix(&s.s("hex")[2 * i..2 * i + 2], 16).expect("hex"))
                .collect(),
            s => s.s("repeat").repeat(count(s)).into_bytes(),
        };
        std::fs::write(&p, data).expect("write");
        if let Some(m) = spec.i("mtime") {
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(m.unsigned_abs());
            let f = std::fs::File::options().write(true).open(&p).expect("open");
            f.set_modified(t).expect("mtime");
        }
        if let Some(mode) = spec.i("mode") {
            let mode = u32::try_from(mode).expect("mode");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).expect("chmod");
        }
    }
}

/// Every path under `root` with its size, mode and mtime (symlinks not followed).
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, u32, std::time::SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let m = std::fs::symlink_metadata(&d).expect("stat");
        out.insert(
            d.clone(),
            (
                m.len(),
                m.permissions().mode(),
                m.modified().expect("mtime"),
            ),
        );
        if m.is_dir() {
            for e in std::fs::read_dir(&d).expect("readdir") {
                stack.push(e.expect("entry").path());
            }
        }
    }
    out
}

fn opt(j: Option<&Json>) -> Option<String> {
    j.and_then(Json::as_str).map(str::to_owned)
}

fn pairs(j: Option<&Json>) -> Vec<(String, String)> {
    j.map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
        .collect()
}

fn run_il(c: &Json) -> Result<String, ViewsError> {
    let env = opt(c.get("architect_session_env"));
    let inp = il::IlInputs {
        projects: pairs(c.get("projects")).into_iter().collect(),
        schedule: c.s("schedule").to_owned(),
        architect_il: opt(c.get("architect_il")),
        architect_session: il::architect_session(&|k| {
            (k == "ARCHITECT_SESSION").then(|| env.clone()).flatten()
        }),
    };
    match c.get("names") {
        Some(names) => il::fleet_il(&inp, NOW, &names.dump()),
        None => Ok(il::il(&inp, NOW)),
    }
}

fn run_projects(c: &Json) -> Result<String, ViewsError> {
    let reg = c.get("registry").cloned().unwrap_or(Json::Null);
    let rows: Vec<Row> = reg
        .arr("rows")
        .iter()
        .map(|r| Row {
            name: r.s("name").to_owned(),
            path: opt(r.get("path")),
            owner: opt(r.get("owner")),
            repo: opt(r.get("repo")),
        })
        .collect();
    let error = reg.get("error").map(|e| ViewsError {
        class: e.as_arr().unwrap_or_default()[0]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        message: e.as_arr().unwrap_or_default()[1]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    });
    let tmux = c.get("tmux").cloned().unwrap_or(Json::Null);
    let lifecycle: Vec<(String, serde_json::Value)> = c
        .get("lifecycle")
        .map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                serde_json::from_str(&v.dump()).expect("lifecycle entry"),
            )
        })
        .collect();
    let allow = pairs(c.get("allow"));
    let view = projects::ProjectsView::new(projects::ProjectsSources {
        registry: Box::new(move || error.clone().map_or_else(|| Ok(rows.clone()), Err)),
        allow: Box::new(move || allow.clone()),
        tmux: Box::new(move |args| {
            assert_eq!(args, ["list-panes", "-a", "-F", projects::TMUX_FMT]);
            match tmux.as_str() {
                Some(_) => projects::TmuxOutcome::Failed,
                None => projects::TmuxOutcome::Ran {
                    code: i32::try_from(tmux.i("code").unwrap_or(0)).unwrap_or(0),
                    stdout: tmux.s("stdout").as_bytes().to_vec(),
                },
            }
        }),
        lifecycle: Box::new(move || Ok(lifecycle.clone())),
        clock: Box::new(|| NOW),
        home: c.s("home").to_owned(),
    });
    view.get(
        &c.get("sess_ids")
            .map_or_else(|| "{}".to_owned(), Json::dump),
    )
}

fn run(view: &str, c: &Json) -> Result<String, ViewsError> {
    match view {
        "il" => run_il(c),
        "archctx" => {
            archctx::architect_ctx(c.s("projects_dir"), c.get("root").and_then(Json::as_str))
        }
        "alerts" => {
            let state = format!("{}/.trusty-mpm/datg/state.json", c.s("il_project"));
            let now = match c.get("now") {
                Some(Json::Float(f)) => *f,
                other => other.and_then(Json::as_i64).unwrap_or(0) as f64,
            };
            alerts::build(Ok(&state), c.s("inbox"), c.s("since"), now)
        }
        "projects" => run_projects(c),
        "viz" => run_viz(c),
        "tasks" => run_tasks(c),
        "pane" => run_pane(c),
        "activity" => run_activity(c),
        "briefs" => run_briefs(c),
        "media" => run_media(c),
        // #12299: W4b slice 5.
        "feed" => run_feed(c),
        "feed_store" => run_feed_store(c),
        "board" => run_board(c),
        other => panic!("unknown view {other}"),
    }
}

/// Expands `$ROOT`/`$ENCROOT`/`{AR}` in every string of a case's call.
fn expand_json(j: &Json, root: &str) -> Json {
    match j {
        Json::Str(s) => Json::Str(expand(s, root)),
        Json::Arr(a) => Json::Arr(a.iter().map(|x| expand_json(x, root)).collect()),
        Json::Obj(o) => Json::Obj(
            o.iter()
                .map(|(k, v)| (expand(k, root), expand_json(v, root)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn check(view: &str) {
    check_kind(view, None);
}

/// Whether every character of `path` encodes alike under `[/.]` and `[^A-Za-z0-9]`.
// #12294: a view whose encoder keeps `_` cannot match a root holding `_`.
// #12910: viz now encodes `_` (`viz_dirs.rs` `enc`); the tasks view keys on
// the stored `[/.]` encoding (`dash_ctx::enc`), which keeps `_`, while this
// harness writes `$ENCROOT` in viz's encoding, so the other views keep this fallback.
fn decodable(path: &Path) -> bool {
    path.to_string_lossy()
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-'))
}

/// A temp dir under `preferred`, or under `/tmp` when `preferred`'s real path is not [`decodable`].
// #12294: a gate job's temp dir may hold `_` (its job id); the result must not depend on it.
fn clean_tempdir(preferred: &Path) -> tempfile::TempDir {
    for base in [preferred, Path::new("/tmp")] {
        let Ok(dir) = tempfile::tempdir_in(base) else {
            continue;
        };
        if std::fs::canonicalize(dir.path()).is_ok_and(|p| decodable(&p)) {
            return dir;
        }
    }
    panic!(
        "no decodable temp dir under {} or /tmp",
        preferred.display()
    );
}

/// Runs the cases of `view` whose `call.kind` is `kind` (every case for `None`).
fn check_kind(view: &str, kind: Option<&str>) {
    // #12910: viz roots stay under the job's temp dir, whatever it holds.
    check_kind_in(view, kind, &std::env::temp_dir(), view != "viz");
}

/// [`check_kind`] with each case's root under `preferred`; with `fallback`,
/// made by [`clean_tempdir`] (so under `/tmp` when `preferred` is not [`decodable`]).
fn check_kind_in(view: &str, kind: Option<&str>, preferred: &Path, fallback: bool) {
    let g = golden(view);
    assert_eq!(g.s("view"), view);
    let cases: Vec<&Json> = g
        .arr("cases")
        .iter()
        .filter(|c| kind.is_none_or(|k| c.get("call").is_some_and(|x| x.s("kind") == k)))
        .collect();
    assert!(!cases.is_empty(), "{view}: no cases");
    let mut failed = Vec::new();
    for case in cases {
        let name = case.s("name");
        let dir = if fallback {
            clean_tempdir(preferred)
        } else {
            tempfile::tempdir_in(preferred).expect("tempdir")
        };
        let base = std::fs::canonicalize(dir.path()).expect("canonical root");
        let base_len = base.to_string_lossy().chars().count();
        assert!(base_len + 2 <= ROOT_LEN, "temp root too long to pad");
        // gen.py pads its root to ROOT_LEN too, so a message cut at 120 cuts at one place.
        let root = base.join("r".repeat(ROOT_LEN - base_len - 1));
        std::fs::create_dir(&root).expect("padded root");
        let root_s = root.to_string_lossy().into_owned();
        materialize(&root_s, case.get("files").expect("files"));
        let before = snapshot(&root);
        let call = expand_json(case.get("call").expect("call"), &root_s);
        let got = run(view, &call);
        if call.s("kind") != "store" {
            assert_eq!(
                before,
                snapshot(&root),
                "{view}/{name}: the view changed the tree"
            );
        }
        let want = case.get("expect").expect("expect");
        let ok = match (&got, want.get("raised")) {
            (Err(e), Some(r)) => shrink(&e.to_string(), &root_s) == r.as_str().unwrap_or_default(),
            (Ok(text), None) => Some(shrink(text, &root_s).as_str()) == want.as_str(),
            _ => false,
        };
        if !ok {
            failed.push(format!(
                "{view}/{name}:\n  got  {got:?}\n  want {}",
                want.dump()
            ));
        }
    }
    assert!(
        failed.is_empty(),
        "{} case(s) differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn il_matches_python_goldens() {
    check("il");
}

#[test]
fn archctx_matches_python_goldens() {
    check("archctx");
}

#[test]
fn alerts_matches_python_goldens() {
    check("alerts");
}

#[test]
fn projects_matches_python_goldens() {
    check("projects");
}

#[test]
fn viz_matches_python_goldens() {
    check_kind("viz", Some("build"));
}

/// Why: the viz goldens failed on a gate host whose temp dir path held `_`.
/// What: the same comparison with every case root under a job temp dir named
/// `job_temp`, no fallback; the goldens hold because `enc` encodes `_`.
/// Test: this test.
#[test]
fn viz_goldens_hold_under_a_temp_dir_with_an_underscore() {
    // #12910: with `enc` keeping `_`, main, days-zero and days-large differ here.
    // Under `/tmp`: macOS's own temp dir leaves too little of ROOT_LEN to pad.
    let outer = tempfile::tempdir_in("/tmp").expect("tempdir");
    let job = outer.path().join("job_temp");
    std::fs::create_dir(&job).expect("job temp dir");
    check_kind_in("viz", None, &job, false);
}

#[test]
fn viz_token_state_matches_python_goldens() {
    check_kind("viz", Some("tokens"));
}

#[test]
fn viz_cached_matches_python_goldens() {
    check_kind("viz", Some("cached"));
}

#[test]
fn viz_with_projects_matches_python_goldens() {
    check_kind("viz", Some("items"));
}

#[test]
fn tasks_matches_python_goldens() {
    check_kind("tasks", Some("build"));
}

#[test]
fn tasks_stream_matches_python_goldens() {
    check_kind("tasks", Some("stream"));
}

/// Why: the tasks view finds the Architect's rows by `project == enc(architect_root)`,
/// and `tasks.db` stores `project` in the `[/.]` encoding (`dash_ctx::enc`).
/// What: the `main` tasks case under a root holding `_`, its `$ENCROOT` written
/// as `cli_ingest` stores it; the Architect chat row must still be there.
/// Test: this test.
#[test]
fn tasks_architect_chat_row_holds_under_a_root_with_an_underscore() {
    // #12910: `tasks.rs` keyed `arch` with `viz_dirs::enc`, which turns `_` into `-`.
    let g = golden("tasks");
    let case = g
        .arr("cases")
        .iter()
        .find(|c| c.s("name") == "main")
        .expect("main case");
    let outer = tempfile::tempdir_in("/tmp").expect("tempdir");
    let job = outer.path().join("job_temp");
    std::fs::create_dir(&job).expect("job temp dir");
    let base = std::fs::canonicalize(&job).expect("canonical root");
    let base_len = base.to_string_lossy().chars().count();
    assert!(base_len + 2 <= ROOT_LEN, "temp root too long to pad");
    let root = base.join("r".repeat(ROOT_LEN - base_len - 1));
    std::fs::create_dir(&root).expect("padded root");
    let root_s = root.to_string_lossy().into_owned();
    let stored = trusty_architect::tasks::track::dash_ctx::enc(&root_s);
    assert!(stored.contains('_'), "the stored key keeps `_`: {stored}");
    let stored_json =
        |j: &Json| Json::parse(&j.dump().replace("$ENCROOT", &stored)).expect("case JSON");
    materialize(&root_s, &stored_json(case.get("files").expect("files")));
    let call = expand_json(&stored_json(case.get("call").expect("call")), &root_s);
    let got = run("tasks", &call).expect("tasks view");
    assert!(
        got.contains("\"chat_label\": \"Architect chat (#view/chat)\""),
        "no Architect chat row: {got}"
    );
}

/// #12299: Python's `connect` raises "unable to open database file" outside
/// the stream's `except`; only a missing column or table, or a lock, streams
/// nothing.
#[test]
fn tasks_stream_unopenable_database_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("tasks.db");
    std::fs::create_dir(&db).expect("a directory where tasks.db should be");
    let inp = tasks::TasksInputs {
        store: Arc::new(FakeStore(Json::Null)),
        il_dir: dir.path().join("il"),
        inbox: dir.path().join("inbox"),
        db,
        repos_root: dir.path().join("repos"),
        architect_root: dir.path().join("arch").display().to_string(),
    };
    let got = tasks::stream(
        &inp,
        &mut tasks::TitleCache::default(),
        Some(NOW - 60.0),
        NOW,
    );
    let err = got.expect_err("an unopenable tasks.db is an error, not an empty stream");
    assert_eq!(err.class, "OperationalError", "{err}");
}

/// #12299: the lock swallow reads the sqlite message, never the db path,
/// so an unopenable tasks.db under a `blocked/` directory is still an error.
#[test]
fn tasks_stream_unopenable_database_under_blocked_dir_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let parent = dir.path().join("blocked");
    std::fs::create_dir(&parent).expect("blocked dir");
    let db = parent.join("tasks.db");
    std::fs::create_dir(&db).expect("a directory where tasks.db should be");
    let inp = tasks::TasksInputs {
        store: Arc::new(FakeStore(Json::Null)),
        il_dir: dir.path().join("il"),
        inbox: dir.path().join("inbox"),
        db,
        repos_root: dir.path().join("repos"),
        architect_root: dir.path().join("arch").display().to_string(),
    };
    let got = tasks::stream(
        &inp,
        &mut tasks::TitleCache::default(),
        Some(NOW - 60.0),
        NOW,
    );
    let err = got.expect_err("a path containing 'locked' is not a lock");
    assert_eq!(err.class, "OperationalError", "{err}");
}

#[test]
fn window_pct_matches_python() {
    check_kind("tasks", Some("window_pct"));
}

#[test]
fn slice2_goldens_record_the_frozen_source() {
    for (view, script) in [
        ("viz", "dashboard_viz.py"),
        ("tasks", "dashboard_tasks.py"),
        ("tasks", "factory_tasks.py"),
    ] {
        let g = golden(view);
        let src = g.get("source").expect("source");
        assert_eq!(src.s("repo"), "architect");
        assert_eq!(src.s("commit").len(), 40, "{view}: full freeze sha");
        assert!(
            src.get("scripts").and_then(|x| x.get(script)).is_some(),
            "{view}: {script} recorded"
        );
    }
}

#[test]
fn goldens_record_the_frozen_source() {
    for view in ["il", "archctx", "alerts", "projects"] {
        let g = golden(view);
        let src = g.get("source").expect("source");
        assert_eq!(src.s("repo"), "architect");
        assert_eq!(src.s("commit").len(), 40, "{view}: full freeze sha");
        let scripts = src.get("scripts").expect("scripts");
        let want = format!("dashboard_{view}.py");
        assert!(scripts.get(&want).is_some(), "{view}: {want} recorded");
    }
}

// ---------------------------------------------------------------- slice 2

/// Builds an SQLite database at `p` from `script` with the host `sqlite3`.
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

/// `FakeStore`: the case's documents per collection; `"error"` fails.
struct FakeStore(Json);

impl viz::DocStore for FakeStore {
    fn list_docs(&self, coll: &str) -> Result<Vec<serde_json::Value>, String> {
        match self.0.get(coll) {
            Some(Json::Str(_)) => Err("collection unreadable".into()),
            Some(v) => serde_json::from_str(&v.dump()).map_err(|e| e.to_string()),
            None => Ok(Vec::new()),
        }
    }
}

/// `PassCache`: computes on every get, keeping the cursor.
#[derive(Default)]
struct PassCache {
    cursor: RefCell<Option<String>>,
}

impl viz::VizCache for PassCache {
    fn get(
        &self,
        name: &str,
        schema: i64,
        compute: viz::VizCompute,
        _wait: bool,
    ) -> Result<String, ViewsError> {
        let (payload, cursor) = compute(self.cursor.take())?;
        self.cursor.replace(Some(cursor));
        Ok(format!(
            "{{\"name\": \"{name}\", \"schema\": {schema}, \"payload\": {payload}}}"
        ))
    }
}

fn num(j: Option<&Json>) -> f64 {
    match j {
        Some(Json::Float(f)) => *f,
        other => other.and_then(Json::as_i64).unwrap_or(0) as f64,
    }
}

fn viz_inputs(c: &Json) -> viz::VizInputs {
    let env = opt(c.get("architect_session_env"));
    let reg = c.get("registry").cloned().unwrap_or(Json::Null);
    let rows: Vec<Row> = reg
        .arr("rows")
        .iter()
        .map(|r| Row {
            name: r.s("name").to_owned(),
            path: opt(r.get("path")),
            owner: opt(r.get("owner")),
            repo: opt(r.get("repo")),
        })
        .collect();
    let error = reg
        .get("error")
        .map(|e| e.as_str().unwrap_or_default().to_owned());
    viz::VizInputs {
        store: Arc::new(FakeStore(c.get("store").cloned().unwrap_or(Json::Null))),
        token_file: PathBuf::from(c.s("token_file")),
        projects: pairs(c.get("projects")),
        il_schedule: c.s("schedule").to_owned(),
        architect_il: opt(c.get("architect_il")),
        architect_session: il::architect_session(&|k| {
            (k == "ARCHITECT_SESSION").then(|| env.clone()).flatten()
        }),
        registry: Arc::new(move || error.clone().map_or_else(|| Ok(rows.clone()), Err)),
        projects_root: c.s("projects_root").to_owned(),
        clock: Arc::new(|| NOW),
    }
}

fn run_viz(c: &Json) -> Result<String, ViewsError> {
    match c.s("kind") {
        "tokens" => {
            let prev = match (c.get("prev_file"), c.get("prev")) {
                (Some(f), _) => Some(viz::read_token_state(
                    Path::new(f.as_str().unwrap_or_default()),
                    None,
                )?),
                (None, Some(p)) => viz::TokenState::from_json(&p.dump()),
                (None, None) => None,
            };
            Ok(viz::read_token_state(Path::new(c.s("file")), prev.as_ref())?.to_json())
        }
        "items" => {
            let docs = c.get("docs").map_or_else(|| "[]".to_owned(), Json::dump);
            viz::with_projects(&docs, &viz::tm_session_projects(Path::new(c.s("mpm_root"))))
        }
        "cached" => {
            let (cache, inp) = (PassCache::default(), Arc::new(viz_inputs(c)));
            let days = c.i("days").unwrap_or(7);
            let first = viz::cached(&cache, Arc::clone(&inp), days, false)?;
            let second = viz::cached(&cache, inp, days, false)?;
            assert_eq!(first, second, "the incremental refresh changed the payload");
            Ok(second)
        }
        _ => viz::build(&viz_inputs(c), NOW, c.i("days").unwrap_or(7), None),
    }
}

fn run_tasks(c: &Json) -> Result<String, ViewsError> {
    if c.s("kind") == "window_pct" {
        let got: Vec<String> = c
            .arr("pairs")
            .iter()
            .map(|p| {
                let p = p.as_arr().expect("pair");
                trusty_architect::tasks::track::factory::window_pct(&p[0], num(p.get(1)))
                    .to_string()
            })
            .collect();
        return Ok(format!("[{}]", got.join(", ")));
    }
    let inp = tasks::TasksInputs {
        store: Arc::new(FakeStore(c.get("store").cloned().unwrap_or(Json::Null))),
        il_dir: PathBuf::from(c.s("il_dir")),
        inbox: PathBuf::from(c.s("inbox")),
        db: PathBuf::from(c.s("db")),
        repos_root: PathBuf::from(c.s("repos_root")),
        architect_root: c.s("architect_root").to_owned(),
    };
    if c.s("kind") == "stream" {
        let since = c.get("since").filter(|s| !matches!(s, Json::Null));
        let since = since.map(|s| num(Some(s)));
        return tasks::stream(&inp, &mut tasks::TitleCache::default(), since, NOW);
    }
    tasks::build(&inp, NOW, c.i("days").unwrap_or(7))
}

// ---------------------------------------------------------------- slice 3

#[test]
fn pane_matches_python_goldens() {
    check_kind("pane", Some("capture"));
}

#[test]
fn pane_tail_matches_python_goldens() {
    check_kind("pane", Some("tail"));
}

#[test]
fn activity_matches_python_goldens() {
    check("activity");
}

#[test]
fn slice3_goldens_record_the_frozen_source() {
    for (view, script) in [
        ("pane", "dashboard_pane.py"),
        ("pane", "dashboard_pane_tail.py"),
        ("pane", "dashboard_mask.py"),
        ("activity", "dashboard_tasks.py"),
    ] {
        let g = golden(view);
        let src = g.get("source").expect("source");
        assert_eq!(src.s("repo"), "architect");
        assert_eq!(src.s("commit").len(), 40, "{view}: full freeze sha");
        assert!(
            src.get("scripts").and_then(|x| x.get(script)).is_some(),
            "{view}: {script} recorded"
        );
    }
}

/// A JSON string as Python's `json.dumps` writes an ASCII one.
fn jstr(s: &str) -> String {
    assert!(s.is_ascii(), "argv is ASCII");
    serde_json::to_string(s).expect("string")
}

/// The `i`-th answer of a fake's list (the last repeats).
fn nth(spec: &[Json], i: usize) -> &Json {
    &spec[i.min(spec.len() - 1)]
}

fn bytes_of(r: &Json, text_key: &str, hex_key: &str) -> Vec<u8> {
    match r.get(hex_key).and_then(Json::as_str) {
        Some(h) => (0..h.len() / 2)
            .map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).expect("hex"))
            .collect(),
        None => r.s(text_key).as_bytes().to_vec(),
    }
}

/// `capture` per call against one cache and a fake tmux; the answer is
/// `{"results": [...], "argv": [...]}` as gen_slice3.py records it.
fn run_capture(c: &Json) -> Result<String, ViewsError> {
    let tmux = c.get("tmux").expect("tmux");
    let used: RefCell<BTreeMap<String, usize>> = RefCell::default();
    let argv: RefCell<Vec<String>> = RefCell::default();
    let run = |args: &[&str]| -> pane::TmuxRun {
        let verb = args[0];
        let mut all = vec!["tmux"];
        all.extend_from_slice(args);
        argv.borrow_mut().push(format!(
            "[{}]",
            all.iter().map(|a| jstr(a)).collect::<Vec<_>>().join(", ")
        ));
        let mut u = used.borrow_mut();
        let n = u.entry(verb.to_owned()).or_insert(0);
        let r = nth(tmux.arr(verb), *n).clone();
        *n += 1;
        if r.as_str().is_some() {
            return pane::TmuxRun::Failed;
        }
        pane::TmuxRun::Ran {
            code: i32::try_from(r.i("code").unwrap_or(0)).expect("code"),
            stdout: bytes_of(&r, "stdout", "hex"),
            stderr: bytes_of(&r, "stderr", "stderr_hex"),
        }
    };
    let cache = pane::PaneCache::default();
    let mut results = Vec::new();
    for k in c.arr("calls") {
        let now = num(k.get("now"));
        let use_cache = !matches!(k.get("use_cache"), Some(Json::Bool(false)));
        let got = pane::capture(
            k.s("session"),
            k.get("lines").and_then(Json::as_str),
            &run,
            &|| now,
            &cache,
            use_cache,
        )?;
        results.push(got.to_json());
    }
    Ok(format!(
        "{{\"results\": [{}], \"argv\": [{}]}}",
        results.join(", "),
        argv.borrow().join(", ")
    ))
}

/// The fake `fleet-poll.py` poller of a `tail` case.
struct FakePoller {
    panes: Json,
    captures: Vec<Json>,
    used: RefCell<usize>,
    log: RefCell<Vec<String>>,
}

fn raised(msg: &str) -> pane_tail::PollFail {
    pane_tail::PollFail::Raised(ViewsError {
        class: "OSError".into(),
        message: msg.into(),
    })
}

impl pane_tail::PanePoller for FakePoller {
    fn list_panes(&self) -> Result<Vec<serde_json::Value>, pane_tail::PollFail> {
        if let Some(e) = self.panes.get("error") {
            return Err(pane_tail::PollFail::Tmux(
                e.as_str().unwrap_or_default().into(),
            ));
        }
        if let Some(e) = self.panes.get("raise") {
            return Err(raised(e.as_str().unwrap_or_default()));
        }
        Ok(serde_json::from_str(&self.panes.dump()).expect("panes"))
    }

    fn capture_pane(
        &self,
        pane: &serde_json::Value,
        history: usize,
        join: bool,
    ) -> Result<serde_json::Value, pane_tail::PollFail> {
        self.log.borrow_mut().push(format!(
            "[{}, {history}, {join}]",
            jstr(pane["pane"].as_str().expect("pane id"))
        ));
        let i = self.used.replace_with(|n| *n + 1);
        let spec = nth(&self.captures, i);
        if let Some(e) = spec.get("error") {
            return Err(pane_tail::PollFail::Tmux(
                e.as_str().unwrap_or_default().into(),
            ));
        }
        if let Some(e) = spec.get("raise") {
            return Err(raised(e.as_str().unwrap_or_default()));
        }
        if let Some(v) = spec.get("value") {
            return Ok(serde_json::from_str(&v.dump()).expect("value"));
        }
        if let Some(r) = spec.get("repeat") {
            let n = usize::try_from(spec.i("count").unwrap_or(0)).expect("count");
            return Ok(serde_json::Value::String(
                r.as_str().unwrap_or_default().repeat(n),
            ));
        }
        Ok(serde_json::Value::String(
            spec.as_str().expect("capture text").into(),
        ))
    }
}

/// `session_pane_tail` per call against one provider; the answer is
/// `{"results": [...], "captures": [...]}` as gen_slice3.py records it.
fn run_tail(c: &Json) -> Result<String, ViewsError> {
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let read = Arc::clone(&clock);
    let poller = FakePoller {
        panes: c.get("panes").cloned().unwrap_or(Json::Null),
        captures: c.arr("captures").to_vec(),
        used: RefCell::new(0),
        log: RefCell::default(),
    };
    let prov = pane_tail::PaneTailProvider::new(
        poller,
        pane_tail::TTL,
        Box::new(move || f64::from_bits(read.load(std::sync::atomic::Ordering::SeqCst))),
    );
    let mut results = Vec::new();
    for k in c.arr("calls") {
        clock.store(
            num(k.get("now")).to_bits(),
            std::sync::atomic::Ordering::SeqCst,
        );
        let n = k.get("n").and_then(Json::as_i64);
        results.push(prov.session_pane_tail(k.s("name"), n)?.to_json());
    }
    Ok(format!(
        "{{\"results\": [{}], \"captures\": [{}]}}",
        results.join(", "),
        prov.poller().log.borrow().join(", ")
    ))
}

fn run_pane(c: &Json) -> Result<String, ViewsError> {
    match c.s("kind") {
        "tail" => run_tail(c),
        _ => run_capture(c),
    }
}

fn run_activity(c: &Json) -> Result<String, ViewsError> {
    let items: Vec<(String, std::collections::BTreeSet<String>)> = c
        .get("items")
        .map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| {
            let ids = v
                .as_arr()
                .unwrap_or_default()
                .iter()
                .map(|x| x.as_str().unwrap_or_default().to_owned())
                .collect();
            (k.clone(), ids)
        })
        .collect();
    activity::activity(&items, num(c.get("now")), Path::new(c.s("db")))
}

// ---------------------------------------------------------------- slice 4

#[test]
fn briefs_matches_python_goldens() {
    check("briefs");
}

#[test]
fn media_matches_python_goldens() {
    check_kind("media", Some("resolve"));
    check_kind("media", Some("list"));
}

#[test]
fn media_ids_matches_python_goldens() {
    check_kind("media", Some("store"));
}

#[test]
fn slice4_goldens_record_the_frozen_source() {
    for (view, script) in [
        ("briefs", "brief_views.py"),
        ("briefs", "brief_ids.py"),
        ("media", "dashboard_media.py"),
        ("media", "brief_views.py"),
        ("media", "dashboard_store.py"),
    ] {
        let g = golden(view);
        let src = g.get("source").expect("source");
        assert_eq!(src.s("repo"), "architect");
        assert_eq!(src.s("commit").len(), 40, "{view}: full freeze sha");
        assert!(
            src.get("scripts").and_then(|x| x.get(script)).is_some(),
            "{view}: {script} recorded"
        );
    }
}

/// A string as Python's `json.dumps` writes it (`ensure_ascii=True`).
fn py_jstr(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

fn py_list(items: &[String]) -> String {
    format!("[{}]", items.join(", "))
}

fn raised_json(e: &ViewsError) -> String {
    format!("{{\"raised\": {}}}", py_jstr(&e.to_string()))
}

fn strs(j: &Json) -> Vec<String> {
    j.as_arr()
        .unwrap_or_default()
        .iter()
        .map(|x| x.as_str().unwrap_or_default().to_owned())
        .collect()
}

fn projects_of(c: &Json) -> Vec<(String, String)> {
    c.arr("projects")
        .iter()
        .map(|p| {
            let v = strs(p);
            (v[0].clone(), v[1].clone())
        })
        .collect()
}

/// gen_slice4.DENIED.
fn deny(segs: &[String], name: &str) -> bool {
    segs.iter()
        .any(|x| x.starts_with('.') || x == "node_modules" || x == "target")
        || name.to_lowercase().contains("secret")
}

fn run_briefs(c: &Json) -> Result<String, ViewsError> {
    match c.s("kind") {
        "parse" => Ok(py_list(
            &c.arr("paths")
                .iter()
                .map(
                    |p| match briefs::parse_brief_json(p.as_str().unwrap_or_default()) {
                        Ok(t) => format!("{{\"ok\": {t}}}"),
                        Err(e) => raised_json(&e),
                    },
                )
                .collect::<Vec<_>>(),
        )),
        "mark" => {
            let rows = c.get("rows").map_or_else(|| "[]".into(), Json::dump);
            let items = c.get("items").map(Json::dump);
            let pinned = c.get("pinned").map_or_else(|| "[]".into(), Json::dump);
            let for_you = items.as_deref().map(|i| (i, pinned.as_str()));
            briefs::mark_briefs(&rows, c.s("registry"), for_you)
        }
        "roots" => {
            let projects = projects_of(c);
            Ok(py_list(
                &c.arr("queries")
                    .iter()
                    .map(|q| {
                        let a = q.as_arr().unwrap_or_default();
                        let roots = briefs::project_roots(
                            &projects,
                            a[0].as_str().unwrap_or_default(),
                            &strs(&a[1]),
                            c.s("archive"),
                        );
                        py_list(&roots.iter().map(|r| py_jstr(r)).collect::<Vec<_>>())
                    })
                    .collect::<Vec<_>>(),
            ))
        }
        _ => {
            let mut got = briefs::archived_files(&projects_of(c), c.s("archive"));
            got.sort();
            Ok(py_list(
                &got.iter()
                    .map(|(p, segs, real)| {
                        let segs: Vec<String> = segs.iter().map(|s| py_jstr(s)).collect();
                        format!("[{}, {}, {}]", py_jstr(p), py_list(&segs), py_jstr(real))
                    })
                    .collect::<Vec<_>>(),
            ))
        }
    }
}

/// Every file path under `root`, dot names left out, as gen_slice4._tree lists them.
fn tree(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("readdir") {
            let p = e.expect("entry").path();
            let name = p.file_name().expect("name").to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if std::fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
                if !std::fs::symlink_metadata(&p)
                    .expect("lstat")
                    .file_type()
                    .is_symlink()
                {
                    stack.push(p);
                }
            } else {
                let rel = p.strip_prefix(root).expect("under root");
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

fn run_media(c: &Json) -> Result<String, ViewsError> {
    let projects = projects_of(c);
    let archive = c.s("archive");
    let briefs_json = c.get("briefs").map_or_else(|| "[]".into(), Json::dump);
    let types = strs(c.get("types").unwrap_or(&Json::Null));
    let types: Vec<&str> = types.iter().map(String::as_str).collect();
    match c.s("kind") {
        "resolve" => Ok(py_list(
            &c.arr("queries")
                .iter()
                .map(|q| {
                    let a = q.as_arr().unwrap_or_default();
                    let md = matches!(a[2], Json::Bool(true));
                    let p = a[0].as_str().unwrap_or_default();
                    media::resolve_media(&projects, p, &strs(&a[1]), &deny, md, archive)
                        .map_or_else(|| "null".to_owned(), |r| py_jstr(&r))
                })
                .collect::<Vec<_>>(),
        )),
        "list" => media::media_rows(None, &projects, &types, &deny, &briefs_json, archive),
        _ => {
            let root = archive
                .strip_suffix("/archive")
                .expect("archive under root");
            let store = if c.get("no_store").is_some_and(Json::truthy) {
                None
            } else {
                let clock = Arc::new(trusty_architect::FakeClock::new(NOW));
                Some(media_ids::MediaStore::open(
                    &format!("{root}/oq"),
                    "dir",
                    "views-test",
                    clock,
                )?)
            };
            let got = match c.s("op") {
                "rows" => media::media_rows(
                    store.as_ref(),
                    &projects,
                    &types,
                    &deny,
                    &briefs_json,
                    archive,
                ),
                "brief_rows" => {
                    media::brief_rows(store.as_ref(), &projects, &briefs_json, &deny, archive)
                }
                _ => media_ids::archive_media(
                    store.as_ref().expect("archive needs a store"),
                    &projects,
                    c.s("id"),
                    &deny,
                    archive,
                    &|| "20251202T182640Z".to_owned(),
                ),
            };
            let result = got.unwrap_or_else(|e| raised_json(&e));
            let docs = match &store {
                Some(s) => s.media_docs_json()?,
                None => "[]".to_owned(),
            };
            let files: Vec<String> = tree(Path::new(root)).iter().map(|f| py_jstr(f)).collect();
            Ok(format!(
                "{{\"result\": {result}, \"docs\": {docs}, \"tree\": {}}}",
                py_list(&files)
            ))
        }
    }
}

// ---------------------------------------------------------------- slice 5 (#12299)

#[test]
fn feed_matches_python_goldens() {
    check("feed");
}

#[test]
fn feed_store_matches_python_goldens() {
    check("feed_store");
}

#[test]
fn board_matches_python_goldens() {
    check("board");
}

#[test]
fn slice5_goldens_record_the_frozen_source() {
    for (view, script) in [
        ("feed", "dashboard_feed.py"),
        // #12299: gen_slice5.SOURCE_KEYS records this blob under a key gitleaks does not read as a credential.
        ("feed", "token_watch.py#blob"),
        ("feed_store", "dashboard_feed.py"),
        ("feed_store", "dashboard_store.py"),
        ("board", "board_feed.py"),
        ("board", "user_state.py"),
    ] {
        let g = golden(view);
        let src = g.get("source").expect("source");
        assert_eq!(src.s("repo"), "architect");
        // #12299: the slice 5 freeze (Architect checkout HEAD at port time).
        assert_eq!(
            src.s("commit"),
            "13d320864616d09fdef923f4016adfd5647ba0f8",
            "{view}"
        );
        assert!(
            src.get("scripts").and_then(|x| x.get(script)).is_some(),
            "{view}: {script} recorded"
        );
    }
}

/// gen_slice5.call_feed: `build_feed` on the case's inputs.
fn run_feed(c: &Json) -> Result<String, ViewsError> {
    let inp = feed::FeedInputs {
        now: NOW,
        bases: strs(c.get("bases").unwrap_or(&Json::Null)),
        names: c
            .arr("names")
            .iter()
            .map(|p| {
                let v = strs(p);
                (v[0].clone(), v[1].clone())
            })
            .collect(),
        state_path: c.s("state").to_owned(),
        hourly_path: c.s("hourly").to_owned(),
        live: c
            .get("live")
            .filter(|v| !matches!(v, Json::Null))
            .map(Json::dump),
    };
    feed::build_feed_json(&inp)
}

/// The dir store at `<root>/oq` with the golden clock and no environment.
fn feed_store_at(root: &str, actor: Option<&str>) -> Result<feed_store::FeedStore, ViewsError> {
    let clock = Arc::new(trusty_architect::FakeClock::new(NOW));
    feed_store::FeedStore::open(
        &format!("{root}/oq"),
        actor,
        &|_| None,
        Path::new("/"),
        PathBuf::new(),
        clock,
    )
}

/// gen_slice5._docs5: the accounts, sessions and meta documents.
fn docs5(st: &mut feed_store::FeedStore, colls: &[&str]) -> Vec<String> {
    colls
        .iter()
        .map(|c| st.docs_json(c).unwrap_or_else(|e| raised_json(&e)))
        .collect()
}

/// gen_slice5.call_feed_store.
fn run_feed_store(c: &Json) -> Result<String, ViewsError> {
    let root = c.s("root").to_owned();
    let mut st = feed_store_at(&root, Some("poller"))?;
    let result = match c.s("op") {
        "latest" => {
            feed_store::latest_accounts_json(c.s("ledger")).unwrap_or_else(|e| raised_json(&e))
        }
        "accounts" => {
            let acc = c.get("accounts").map_or_else(|| "{}".into(), Json::dump);
            match feed_store::write_accounts_json(&mut st, &acc) {
                Ok(w) => py_list(&w.iter().map(|s| py_jstr(s)).collect::<Vec<_>>()),
                Err(e) => raised_json(&e),
            }
        }
        _ => feed_store::apply_feed_json(
            &c.get("feed").map_or_else(|| "{}".into(), Json::dump),
            &mut st,
        )?,
    };
    let stderr = st.take_stderr();
    let d = docs5(&mut st, &["accounts", "sessions", "meta"]);
    let files: Vec<String> = tree(Path::new(&root)).iter().map(|f| py_jstr(f)).collect();
    Ok(format!(
        "{{\"result\": {result}, \"docs\": {{\"accounts\": {}, \"sessions\": {}, \"meta\": {}}}, \"tree\": {}, \"stderr\": {}}}",
        d[0],
        d[1],
        d[2],
        py_list(&files),
        py_jstr(&stderr)
    ))
}

/// gen_slice5.call_board's fake runner: the first answer whose `match`
/// strings all occur in the joined argv; every call recorded, cut to 60
/// characters per argument.
struct FakeGh {
    answers: Vec<Json>,
    calls: RefCell<Vec<Vec<String>>>,
}

impl board_gh::GhRunner for FakeGh {
    fn run(&self, argv: &[String], _cfg: &str) -> Result<board_gh::GhReply, board_gh::Fail> {
        self.calls
            .borrow_mut()
            .push(argv.iter().map(|a| a.chars().take(60).collect()).collect());
        let joined = argv.join(" ");
        let hit = self.answers.iter().find(|a| {
            strs(a.get("match").unwrap_or(&Json::Null))
                .iter()
                .all(|m| joined.contains(m.as_str()))
        });
        match hit {
            Some(a) if a.get("raise").is_some_and(Json::truthy) => Err(board_gh::Fail::Runtime(
                "FileNotFoundError: [Errno 2] No such file or directory: 'gh'".into(),
            )),
            Some(a) => Ok(board_gh::GhReply {
                code: i32::try_from(a.i("code").unwrap_or(0)).unwrap_or(1),
                stdout: a
                    .get("stdout")
                    .and_then(Json::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                stderr: a
                    .get("stderr")
                    .and_then(Json::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }),
            None => Ok(board_gh::GhReply {
                code: 1,
                stdout: String::new(),
                stderr: "no fake answer\n".into(),
            }),
        }
    }
}

/// A rig board from the golden's board dict.
fn rig_board(b: &Json) -> trusty_architect::architect_config::RigBoard {
    trusty_architect::architect_config::RigBoard {
        key: b.s("key").to_owned(),
        owner: b.s("owner").to_owned(),
        kind: b
            .get("kind")
            .and_then(Json::as_str)
            .unwrap_or("organization")
            .to_owned(),
        number: b.i("number").unwrap_or(0),
        gh_config: b.s("gh_config").to_owned(),
        url: b.s("url").to_owned(),
        sessions: strs(b.get("sessions").unwrap_or(&Json::Null)),
        min_interval_s: b.i("min_interval_s").unwrap_or(0),
    }
}

/// gen_slice5.call_board.
fn run_board(c: &Json) -> Result<String, ViewsError> {
    let root = c.s("root").to_owned();
    let boards: Vec<_> = c.arr("boards").iter().map(rig_board).collect();
    let gh = FakeGh {
        answers: c.arr("gh").to_vec(),
        calls: RefCell::new(Vec::new()),
    };
    let open = |actor: Option<&str>| feed_store_at(&root, actor);
    let r = board::BoardRun {
        now: NOW,
        state_path: c.s("state"),
        boards: &boards,
        force: c.get("force").is_some_and(Json::truthy),
        dry_run: c.get("dry_run").is_some_and(Json::truthy),
        user_state: c
            .get("user_state")
            .and_then(Json::as_str)
            .map(str::to_owned),
        floor: c.i("floor").unwrap_or(board::BUDGET_FLOOR),
        gh: &gh,
        open: &open,
        last_cost: std::cell::Cell::new(0),
    };
    let mut log = String::new();
    let result = board::run(&r, &mut log).map_or_else(|e| raised_json(&e), |o| o.to_json());
    let state =
        std::fs::read_to_string(c.s("state")).map_or_else(|_| "null".to_owned(), |t| py_jstr(&t));
    let mut st = feed_store_at(&root, None)?;
    let docs = st.docs_json("sessions").unwrap_or_else(|e| raised_json(&e));
    let calls: Vec<String> = gh
        .calls
        .borrow()
        .iter()
        .map(|a| py_list(&a.iter().map(|x| py_jstr(x)).collect::<Vec<_>>()))
        .collect();
    Ok(format!(
        "{{\"log\": {}, \"result\": {result}, \"state\": {state}, \"docs\": {docs}, \"calls\": {}, \"last_cost\": {}}}",
        py_jstr(&log),
        py_list(&calls),
        r.last_cost.get()
    ))
}
