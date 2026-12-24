//! Shared harness of the `LiveViews` tests (#12717 PR1): the view goldens
//! of `tests/fixtures/views` materialized as `tests/views_parity.rs` does,
//! and a [`LiveViews`] over a case's inputs and a copy of the serve tree.
#![allow(dead_code)]

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use trusty_architect::build::BuildRig;
use trusty_architect::build::refresh::{GhCall, GhOutcome, GhRunner, RefreshRig};
use trusty_architect::dashboard::serve::ServeOptions;
use trusty_architect::dashboard::serve::live_views::{
    BuildSources, CliSources, EnvFn, LiveSources, LiveViews,
};
use trusty_architect::dashboard::views::{ViewsError, il, pane, projects, viz};
use trusty_architect::il::Json;
use trusty_architect::lifecycle::Row;
use trusty_architect::{FakeClock, SystemClock};

/// `tests/views_parity.rs`'s `NOW`, the clock the view goldens were recorded at.
pub const NOW: f64 = 1_764_700_000.25;
/// The padded root length `gen.py` used.
pub const ROOT_LEN: usize = 80;
/// The origin port the handler is told it is served on.
pub const PORT: u16 = 7890;

pub fn golden(view: &str) -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("tests/fixtures/views/golden_{view}.json"));
    Json::parse(&std::fs::read_to_string(&p).expect("golden readable")).expect("golden is JSON")
}

fn enc(root: &str) -> String {
    root.replace(['/', '.'], "-")
}

pub fn expand(s: &str, root: &str) -> String {
    s.replace("$ENCROOT", &enc(root))
        .replace("$ROOT", root)
        .replace("{AR}", "ar")
}

pub fn shrink(s: &str, root: &str) -> String {
    s.replace(root, "$ROOT")
        .replace(&enc(root), "$ENCROOT")
        .replace("ar-T", "{AR}-T")
}

/// Expands `$ROOT`/`$ENCROOT`/`{AR}` in every string of a case's call.
pub fn expand_json(j: &Json, root: &str) -> Json {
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

/// Builds an SQLite database at `p` from `script` with the host `sqlite3`.
pub fn build_db(p: &Path, script: &str) {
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

/// `tests/views_parity.rs`'s `materialize`.
pub fn materialize(root: &str, files: &Json) {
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
            // #12717: `gen.py` expands `$ROOT` in a `repeat` body too (job paths, gitdir lines).
            s => expand(s.s("repeat"), root).repeat(count(s)).into_bytes(),
        };
        std::fs::write(&p, data).expect("write");
        if let Some(m) = spec.i("mtime") {
            let t = std::time::UNIX_EPOCH + Duration::from_secs(m.unsigned_abs());
            let f = std::fs::File::options().write(true).open(&p).expect("open");
            f.set_modified(t).expect("mtime");
        }
        if let Some(mode) = spec.i("mode") {
            let mode = u32::try_from(mode).expect("mode");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).expect("chmod");
        }
    }
}

/// A case root: a temp dir padded to [`ROOT_LEN`], as `gen.py` padded its own.
pub fn padded_root() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    let base = std::fs::canonicalize(dir.path()).expect("canonical root");
    let base_len = base.to_string_lossy().chars().count();
    assert!(base_len + 2 <= ROOT_LEN, "temp root too long to pad");
    let root = base.join("r".repeat(ROOT_LEN - base_len - 1));
    std::fs::create_dir(&root).expect("padded root");
    (dir, root.to_string_lossy().into_owned())
}

/// The case's store: its documents per collection; a string fails.
pub struct CaseStore(pub Json);

impl viz::DocStore for CaseStore {
    fn list_docs(&self, coll: &str) -> Result<Vec<serde_json::Value>, String> {
        match self.0.get(coll) {
            Some(Json::Str(_)) => Err("collection unreadable".into()),
            Some(v) => serde_json::from_str(&v.dump()).map_err(|e| e.to_string()),
            None => Ok(Vec::new()),
        }
    }
}

/// `sort_keys=True`: every object's keys in code-point order, at any depth.
fn sort_keys(j: &Json) -> Json {
    match j {
        Json::Obj(o) => {
            let mut o: Vec<(String, Json)> =
                o.iter().map(|(k, v)| (k.clone(), sort_keys(v))).collect();
            o.sort_by(|(a, _), (b, _)| a.cmp(b));
            Json::Obj(o)
        }
        Json::Arr(a) => Json::Arr(a.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// Why: the production reader must read real store files, not the fake's
/// in-memory documents (#12717 PR1 AC1).
/// What: writes a case's `store` under `root` as a `dir` store writes it,
/// `<coll>/<id>.json` holding the data plus `version` (default 1),
/// `json.dumps(indent=2, sort_keys=True, ensure_ascii=False)` and a final
/// LF (`dashboard_store._render`). A collection the fake fails (a string)
/// gets a document that is not JSON, so the store's own read fails.
/// Test: `live_views_match_the_view_goldens_through_the_on_disk_store`.
// #12717: PR1 critic round, the production `StoreDocs` reader.
pub fn write_store(root: &Path, store: &Json) {
    std::fs::create_dir_all(root).expect("store root");
    for (coll, docs) in store.entries() {
        let dir = root.join(coll);
        std::fs::create_dir_all(&dir).expect("collection dir");
        let Json::Arr(docs) = docs else {
            std::fs::write(dir.join("unreadable.json"), "{").expect("bad document");
            continue;
        };
        for d in docs {
            let mut body: Vec<(String, Json)> = d
                .get("data")
                .map(Json::entries)
                .unwrap_or_default()
                .to_vec();
            body.push(("version".into(), Json::Int(d.i("version").unwrap_or(1))));
            let text = sort_keys(&Json::Obj(body)).dump_indent(2) + "\n";
            std::fs::write(dir.join(format!("{}.json", d.s("id"))), text).expect("document");
        }
    }
}

/// Why: the golden cases must reach the store through the reader the
/// console mounts, not through [`CaseStore`] (#12717 PR1 AC1).
/// What: `store` written to `<dir>/store` by [`write_store`], then the
/// `docs` of [`LiveSources::from_checkout`] (a `StoreDocs`) over a minimal
/// checkout at `<dir>/checkout`, with only `HOME` (`<dir>/home`) in the
/// environment; answers that store root and the reader.
/// Test: `live_views_match_the_view_goldens_through_the_on_disk_store`.
// #12717: PR1 critic round, the production `StoreDocs` reader.
pub fn disk_docs(dir: &Path, store: &Json) -> (PathBuf, Arc<dyn viz::DocStore>) {
    let root = dir.join("store");
    write_store(&root, store);
    let co = dir.join("checkout");
    let tpl = co.join("templates/dashboard");
    std::fs::create_dir_all(&tpl).expect("templates");
    std::fs::write(tpl.join("index.html"), "<html></html>").expect("page");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let home = home.to_string_lossy().into_owned();
    let env: EnvFn = Arc::new(move |k: &str| (k == "HOME").then(|| home.clone()));
    let opts = ServeOptions::from_checkout(&co, &root, PORT, &*env).expect("options");
    let src = LiveSources::from_checkout(&opts, &co, env).expect("sources");
    (root, src.docs)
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

/// A copy of `tests/fixtures/serve/tree` under `dir`: the store and page the
/// handler opens.
pub fn serve_tree(dir: &Path) -> PathBuf {
    let tree = dir.join("tree");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/serve/tree");
    copy_tree(&src, &tree);
    tree
}

/// Architect-mode options over `tree` with `projects` as the allowlist and `inbox`.
pub fn options(tree: &Path, projects: Vec<(String, PathBuf)>, inbox: PathBuf) -> ServeOptions {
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
        inbox,
        config,
        projects: Arc::new(move || projects.clone()),
        tailnet_names: Vec::new(),
        owner_fallback: "the owner".into(),
        viz_cache_dir: None,
        media_ttl: Duration::from_secs(30),
        clock: Arc::new(SystemClock),
        claude_projects: tree.join("claude"),
        tmux: Arc::new(|| Some(["tm-alpha"].map(String::from).into())),
        harness_clock: Arc::new(FakeClock::new(NOW)),
    }
}

/// Sources under `root` with no registry, lifecycle or tmux rows; a case
/// overrides the fields it names.
pub fn sources(root: &Path) -> LiveSources {
    LiveSources {
        architect_root: root.join("arch"),
        il_schedule: root.join("il-schedule.json"),
        architect_il: root.join("il"),
        architect_session: il::architect_session(&|_| None),
        tasks_db: root.join("tasks.db"),
        repos_root: root.join("repos"),
        token_file: root.join("token-hourly.jsonl"),
        archive_root: root.join("archive").to_string_lossy().into_owned(),
        mpm_root: root.join("mpm"),
        home: root.to_string_lossy().into_owned(),
        docs: Arc::new(CaseStore(Json::Null)),
        registry: Arc::new(|| Ok(Vec::new())),
        lifecycle: Arc::new(|| Ok(Vec::new())),
        pane_tmux: Arc::new(|_: &[&str]| pane::TmuxRun::Failed),
        projects_tmux: Arc::new(|_: &[&str]| projects::TmuxOutcome::Failed),
        clock: Arc::new(FakeClock::new(NOW)),
        env: Arc::new(|_: &str| None),
        gh_dirs: Default::default(),
        key_runner: Arc::new(|_: &str| (None, String::new())),
        cli: CliSources {
            file: root.join("cli-profiles.json"),
            roots: Vec::new(),
            home: None,
            env: Vec::new(),
            runner: Arc::new(trusty_architect::profiles::SystemRunner),
            ttl: 60,
        },
        build: build_sources(),
        lifecycle_ctx: lifecycle_ctx(root),
    }
}

/// #12717: PR3b, a lifecycle context under `root` whose ports start
/// children with only `HOME` set; a test that runs the lifecycle replaces it
/// with fake ports.
pub fn lifecycle_ctx(root: &Path) -> trusty_architect::lifecycle::dashboard::CtxFactory {
    let r = root.to_string_lossy().into_owned();
    Arc::new(move || {
        let ports = trusty_architect::lifecycle::SystemPorts::new(
            vec![("HOME".into(), r.clone())],
            Default::default(),
        );
        trusty_architect::lifecycle::Ctx::new(
            Box::new(ports),
            &format!("{r}/archives"),
            &format!("{r}/mem"),
            &format!("{r}/lifecycle.json"),
            &format!("{r}/lifecycle.jsonl"),
        )
    })
}

/// gh that is never reached: a case with no live repos makes no call.
pub struct NoGh;

impl GhRunner for NoGh {
    fn run(&self, _: &GhCall) -> GhOutcome {
        GhOutcome::Os("FileNotFoundError('no gh in tests')".into())
    }
}

/// The Build view's sources with the goldens' rig names (`Owner`, `GATE`),
/// no job log, and a runner that fails (no live repos, no git branch).
// #12717: PR3a-2.
pub fn build_sources() -> BuildSources {
    BuildSources {
        rig: BuildRig {
            owner_label: "Owner".into(),
            runner_host: "GATE".into(),
            runner_match: "evo".into(),
        },
        refresh: RefreshRig {
            priority: Vec::new(),
            gh_dirs: Default::default(),
        },
        jobs_log: None,
        gh: Arc::new(NoGh),
        run: Arc::new(|_: &[String]| Err("FileNotFoundError('no runner in tests')".to_owned())),
    }
}

fn opt(j: Option<&Json>) -> Option<String> {
    j.and_then(Json::as_str).map(str::to_owned)
}

/// A JSON object of strings as ordered pairs.
pub fn pairs(j: Option<&Json>) -> Vec<(String, PathBuf)> {
    j.map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| (k.clone(), PathBuf::from(v.as_str().unwrap_or_default())))
        .collect()
}

/// `ARCHITECT_SESSION` as the case's environment sets it.
pub fn session(c: &Json) -> String {
    let env = opt(c.get("architect_session_env"));
    il::architect_session(&|k| (k == "ARCHITECT_SESSION").then(|| env.clone()).flatten())
}

/// The case's `registry`: rows, or a `[class, message]` error.
pub fn registry(c: &Json) -> Result<Vec<Row>, ViewsError> {
    let reg = c.get("registry").cloned().unwrap_or(Json::Null);
    if let Some(e) = reg.get("error") {
        let (class, message) = match e {
            Json::Arr(a) => (opt(a.first()), opt(a.get(1))),
            other => (Some("BridgeError".into()), opt(Some(other))),
        };
        return Err(ViewsError {
            class: class.unwrap_or_default(),
            message: message.unwrap_or_default(),
        });
    }
    Ok(reg
        .arr("rows")
        .iter()
        .map(|r| Row {
            name: r.s("name").to_owned(),
            path: opt(r.get("path")),
            owner: opt(r.get("owner")),
            repo: opt(r.get("repo")),
        })
        .collect())
}

/// The case's `lifecycle` entries.
pub fn lifecycle(c: &Json) -> Vec<(String, serde_json::Value)> {
    c.get("lifecycle")
        .map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                serde_json::from_str(&v.dump()).expect("lifecycle entry"),
            )
        })
        .collect()
}

/// The case's tmux answer for the Projects view.
pub fn projects_tmux(c: &Json) -> projects::TmuxOutcome {
    let tmux = c.get("tmux").cloned().unwrap_or(Json::Null);
    match tmux.as_str() {
        Some(_) => projects::TmuxOutcome::Failed,
        None => projects::TmuxOutcome::Ran {
            code: i32::try_from(tmux.i("code").unwrap_or(0)).unwrap_or(0),
            stdout: tmux.s("stdout").as_bytes().to_vec(),
        },
    }
}

/// A number field (int or float).
pub fn num(j: Option<&Json>) -> f64 {
    match j {
        Some(Json::Float(f)) => *f,
        other => other.and_then(Json::as_i64).unwrap_or(0) as f64,
    }
}

/// [`LiveViews`] over `opts` and `src`.
pub fn live(opts: &ServeOptions, src: LiveSources) -> LiveViews {
    LiveViews::new(opts, src).expect("the store opens")
}
