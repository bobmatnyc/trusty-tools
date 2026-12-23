//! `serve::live_views` unit tests (#12717 PR1): the checkout readers, the
//! write guard, the alerts route and the deferred answers.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{
    EnvFn, KeyRunner, LiveError, LiveSources, LiveViews, PaneTmuxFn, ProjectsTmuxFn, load_projects,
    production_views,
};
use crate::clock::{Clock, FakeClock};
use crate::dashboard::serve::seam::{Exchange, OwnRoute, ViewError, Views};
use crate::dashboard::serve::{ServeOptions, TmuxProbe};
use crate::dashboard::views::pane::TmuxRun;
use crate::dashboard::views::projects::TmuxOutcome;

/// An environment with only `HOME` set, to `home`.
fn env_for(home: &Path) -> EnvFn {
    let home = home.to_string_lossy().into_owned();
    Arc::new(move |k: &str| (k == "HOME").then(|| home.clone()))
}

/// A minimal checkout: the page and an empty store under `root`.
fn checkout(root: &Path) -> (PathBuf, PathBuf) {
    let tpl = root.join("templates").join("dashboard");
    std::fs::create_dir_all(&tpl).expect("templates");
    std::fs::write(tpl.join("index.html"), "<html></html>").expect("page");
    let store = root.join("local").join("owner-queue");
    std::fs::create_dir_all(&store).expect("store");
    (root.to_path_buf(), store)
}

fn live(root: &Path) -> (ServeOptions, LiveViews) {
    let (co, store) = checkout(root);
    let env = env_for(root);
    let opts = ServeOptions::from_checkout(&co, &store, 7890, &*env).expect("options");
    let src = LiveSources::from_checkout(&opts, &co, env).expect("sources");
    let views = LiveViews::new(&opts, src).expect("views");
    (opts, views)
}

/// An [`Exchange`] over a fixed method and query that records the answer.
struct Ex {
    method: String,
    query: Vec<(String, Vec<String>)>,
    sent: Option<(u16, String)>,
    /// #14001: how many times the route read the body.
    reads: usize,
}

impl Ex {
    fn new(method: &str) -> Self {
        Self {
            method: method.into(),
            query: Vec::new(),
            sent: None,
            reads: 0,
        }
    }
}

impl Exchange for Ex {
    fn method(&self) -> &str {
        &self.method
    }
    fn header(&self, _name: &str) -> Option<&str> {
        None
    }
    fn query(&self) -> &[(String, Vec<String>)] {
        &self.query
    }
    fn port(&self) -> u16 {
        7890
    }
    fn tailnet_names(&self) -> &[String] {
        &[]
    }
    fn read_body(&mut self, _n: usize) -> io::Result<Vec<u8>> {
        self.reads += 1;
        Ok(Vec::new())
    }
    fn send_json(&mut self, status: u16, json: &str) -> io::Result<()> {
        self.sent = Some((status, json.to_owned()));
        Ok(())
    }
    fn err(&mut self, status: u16, code: &str, message: &str) -> io::Result<()> {
        self.sent = Some((status, format!("{code}: {message}")));
        Ok(())
    }
}

#[test]
fn load_projects_reads_root_lines_and_roots_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical");
    let (alpha, beta) = (root.join("alpha"), root.join("beta"));
    std::fs::create_dir_all(&alpha).expect("alpha");
    std::fs::create_dir_all(&beta).expect("beta");
    let pdir = root.join("repo").join("local").join("projects");
    std::fs::create_dir_all(&pdir).expect("projects dir");
    let line = |p: &Path| format!("# A\n- Root: `{}`\n", p.display());
    std::fs::write(pdir.join("alpha.md"), line(&alpha)).expect("alpha.md");
    // No space after the colon: not a root line.
    std::fs::write(
        pdir.join("nospace.md"),
        format!("- Root:`{}`\n", alpha.display()),
    )
    .expect("nospace.md");
    std::fs::write(pdir.join("gone.md"), "- Root `/no/such/dir`\n").expect("gone.md");
    std::fs::write(
        pdir.join("roots.json"),
        format!(
            r#"{{"alpha": "{}", "x/y": "{}", "n": 3}}"#,
            beta.display(),
            beta.display()
        ),
    )
    .expect("roots.json");
    std::fs::create_dir_all(root.join("repo")).expect("repo");
    let got = load_projects(&root.join("repo"));
    assert_eq!(
        got,
        vec![
            ("architect".to_owned(), root.join("repo")),
            ("alpha".to_owned(), beta.clone()),
        ],
        "roots.json overrides, bad names and missing roots drop"
    );
}

#[test]
fn from_checkout_refuses_a_missing_store_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (co, _) = checkout(dir.path());
    let env = env_for(dir.path());
    let missing = dir.path().join("no-store");
    match ServeOptions::from_checkout(&co, &missing, 7890, &*env) {
        Err(LiveError::MissingStoreRoot(p)) => assert_eq!(p, missing),
        Err(e) => panic!("wrong error: {e}"),
        Ok(_) => panic!("a missing store root built options"),
    }
}

#[test]
fn from_checkout_fills_the_architect_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (co, store) = checkout(dir.path());
    let env = env_for(dir.path());
    let opts = ServeOptions::from_checkout(&co, &store, 7891, &*env).expect("options");
    assert_eq!(opts.port, 7891);
    assert_eq!(opts.store_root, store);
    assert_eq!(opts.store_format, "dir");
    assert!(opts.architect());
    assert_eq!(opts.inbox, co.join("inbox"));
    assert_eq!(opts.viz_cache_dir, Some(co.join("local/cache/viz")));
    assert_eq!(opts.owner_fallback, "the owner");
    assert_eq!((opts.projects)()[0].0, "architect");
    let src = LiveSources::from_checkout(&opts, &co, env).expect("sources");
    assert_eq!(src.architect_il, co.join("local/il"));
    assert_eq!(src.tasks_db, co.join("local/cache/tasks.db"));
    assert_eq!(
        src.archive_root,
        co.join("local/briefs-archive").to_string_lossy()
    );
    assert_eq!(src.mpm_root, dir.path().join(".trusty-mpm"));
}

#[test]
fn from_checkout_reads_the_build_rig() {
    // #12717: PR3a-2, the Build view's rig names come from `local/rig.json`.
    let dir = tempfile::tempdir().expect("tempdir");
    let (co, store) = checkout(dir.path());
    let rig = r#"{"runner_name": "GATE", "runner_jobs_log": "~/jobs.log", "priority_repos": ["org-a/alpha"]}"#;
    std::fs::write(co.join("local/rig.json"), rig).expect("rig");
    let env = env_for(dir.path());
    let opts = ServeOptions::from_checkout(&co, &store, 7891, &*env).expect("options");
    let src = LiveSources::from_checkout(&opts, &co, env).expect("sources");
    assert_eq!(src.build.rig.runner_host, "GATE");
    assert_eq!(src.build.rig.runner_match, "gate");
    assert_eq!(src.build.refresh.priority, vec!["org-a/alpha".to_owned()]);
    assert_eq!(src.build.jobs_log, Some(dir.path().join("jobs.log")));
    let (co2, store2) = checkout(&dir.path().join("bare"));
    let opts =
        ServeOptions::from_checkout(&co2, &store2, 7891, &*env_for(dir.path())).expect("options");
    let src = LiveSources::from_checkout(&opts, &co2, env_for(dir.path())).expect("sources");
    assert_eq!(
        src.build.jobs_log, None,
        "an unset job log reads no job lines"
    );
}

/// #12717: PR3b, the dashboard's lifecycle context is the standalone
/// binary's: state and ledger in `local/`, archives under the home.
#[test]
fn from_checkout_builds_the_lifecycle_context() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (co, store) = checkout(dir.path());
    let env = env_for(dir.path());
    let opts = ServeOptions::from_checkout(&co, &store, 7891, &*env).expect("options");
    let src = LiveSources::from_checkout(&opts, &co, env).expect("sources");
    let ctx = (src.lifecycle_ctx)();
    let local = co.join("local");
    assert_eq!(
        ctx.state,
        local.join("project-lifecycle.json").to_string_lossy()
    );
    assert_eq!(
        ctx.ledger,
        local.join("project-lifecycle.jsonl").to_string_lossy()
    );
    let home = dir.path().to_string_lossy();
    let archives = format!("{home}/trusty-mpm-projects/archives"); // path-literal: allow (#12287)
    assert_eq!(ctx.archive_root, archives);
    assert_eq!(ctx.memory_root, format!("{home}/.trusty-memory/archives"));
}

/// #12717: PR3c-1, the cancel's guard is the CSRF guard: a stale token,
/// a foreign Origin and a non-POST are refused; this instance's token is
/// admitted.
#[test]
fn live_views_refuse_every_guarded_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, views) = live(dir.path());
    let token = views.csrf.token().expect("a token").to_owned();
    let headers = |origin: &'static str, sent: String| {
        move |n: &str| match n {
            "Host" => Some("127.0.0.1:7890".to_owned()),
            "Origin" => Some(origin.to_owned()),
            "Content-Type" => Some("application/json".to_owned()),
            "X-Dash-Secrets-CSRF" => Some(sent.clone()),
            _ => None,
        }
    };
    let stale = headers("http://127.0.0.1:7890", "token".to_owned());
    let foreign = headers("https://evil.example", token.clone());
    let own = headers("http://127.0.0.1:7890", token);
    let refused = |s: u16, c: &str, m: &str| Some((s, c.to_owned(), m.to_owned()));
    let stale_msg = "CSRF token missing or stale; reload the page";
    assert_eq!(
        views.write_refusal("POST", "list", &stale),
        refused(403, "permission_denied", stale_msg)
    );
    assert_eq!(
        views.write_refusal("POST", "list", &foreign),
        refused(403, "permission_denied", "origin not allowed")
    );
    assert_eq!(
        views.write_refusal("DELETE", "list", &own),
        refused(405, "method_not_allowed", "POST only")
    );
    assert_eq!(views.write_refusal("POST", "list", &own), None);
}

/// Why: a refused lifecycle write must not read its body (#14001).
/// What: `POST /api/projects/plan` with no Origin is the guard's 403 and
/// [`Exchange::read_body`] is never called.
/// Test: this one.
#[test]
fn a_refused_lifecycle_write_reads_no_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, views) = live(dir.path());
    let mut ex = Ex::new("POST");
    views
        .handle(OwnRoute::Lifecycle, &["plan".to_owned()], &mut ex)
        .expect("403");
    assert_eq!(
        ex.sent,
        Some((403, "permission_denied: Origin required".to_owned()))
    );
    assert_eq!(ex.reads, 0, "the refused request's body was read");
}

#[test]
fn live_views_alerts_answer_and_deferred_routes_404() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, views) = live(dir.path());
    let mut ex = Ex::new("GET");
    views
        .handle(OwnRoute::Alerts, &[], &mut ex)
        .expect("alerts answers");
    let (status, body) = ex.sent.take().expect("an answer");
    assert_eq!(status, 200, "{body}");
    assert!(
        body.starts_with("{\"reminders\": [], \"messages\": []"),
        "{body}"
    );
    let mut ex = Ex::new("POST");
    views.handle(OwnRoute::Alerts, &[], &mut ex).expect("405");
    assert_eq!(ex.sent.map(|s| s.0), Some(405));
    // #12717: PR3b, a lifecycle path with no verb is the guard's 404.
    for route in [OwnRoute::Secrets, OwnRoute::Lifecycle] {
        let mut ex = Ex::new("POST");
        views.handle(route, &[], &mut ex).expect("404");
        assert_eq!(
            ex.sent,
            Some((404, "not_found: no such path".to_owned())),
            "{route:?}"
        );
    }
    // #12717: PR3b, add and remind are served behind the guard: no Origin is 403.
    for route in [OwnRoute::Add, OwnRoute::Remind] {
        let mut ex = Ex::new("POST");
        views.handle(route, &[], &mut ex).expect("403");
        assert_eq!(
            ex.sent,
            Some((403, "permission_denied: Origin required".to_owned())),
            "{route:?}"
        );
    }
    // #12717: PR3c-1, the share write is behind the same guard; the port
    // sends its own JSON body.
    let mut ex = Ex::new("POST");
    views.handle(OwnRoute::Share, &[], &mut ex).expect("403");
    let origin_required = r#"{"error": "Origin required", "code": "permission_denied"}"#;
    assert_eq!(ex.sent, Some((403, origin_required.to_owned())));
    // #12717: PR3c-1, the share status read is unguarded: no query is 400.
    let mut ex = Ex::new("GET");
    views.handle(OwnRoute::Share, &[], &mut ex).expect("400");
    assert_eq!(ex.sent.map(|s| s.0), Some(400));
    // #12717: PR3c-1, an unknown media id is the store's 404.
    match views.archive_media("B0001") {
        Err(ViewError::Store { status: 404, .. }) => {}
        other => panic!("expected the store's 404, got {other:?}"),
    }
    let not_found = ViewError::Store {
        status: 404,
        code: "not_found".into(),
        message: "no such path".into(),
    };
    // #12717: PR3a-2 serves the brief list; a checkout with no briefs lists none.
    assert_eq!(views.brief_rows(), Ok("[]".to_owned()));
    assert_eq!(views.check_updates("T01"), Err(not_found));
    assert_eq!(views.doc_sync(dir.path(), false), Ok(None));
}

#[test]
fn production_views_annotate_with_the_token_ledger() {
    // #13508: HOME holds the transcript tree `task_tokens.TRANSCRIPT_BASE`
    // names, so the production views carry a token ledger: an open task's
    // `movement.tokens` is an object. Before #13508 it was always null.
    let dir = tempfile::tempdir().expect("tempdir");
    let (co, store) = checkout(dir.path());
    let base = dir
        .path()
        .join(".trusty-tools/trusty-mpm/claude-config/projects");
    std::fs::create_dir_all(&base).expect("transcript tree");
    let env = env_for(dir.path());
    let opts = ServeOptions::from_checkout(&co, &store, 7890, &*env).expect("options");
    let src = LiveSources::from_checkout(&opts, &co, env).expect("sources");
    let views = production_views(&opts, src).expect("production views");
    let list = r#"[{"id": "T01", "version": 1, "data": {"kind": "task", "status": "open", "title": "synthetic"}}]"#;
    let out: serde_json::Value =
        serde_json::from_str(&views.annotate_items(list.to_owned()).expect("annotate"))
            .expect("json list");
    let tokens = &out[0]["data"]["movement"]["tokens"];
    assert!(tokens.is_object(), "movement.tokens: {tokens}");
}

/// 2026-11-20T12:00:00Z: the registry fixture's transcript hour.
const REG_NOW: f64 = 1_795_176_000.0;

/// #13676: a checkout under `dir` whose HOME holds two transcripts (one
/// attributed turn in `sess1`, one unattributed in `sess2`, 35 units each)
/// and a registry naming both `tm-alpha`; the options and sources share ONE
/// fake clock at [`REG_NOW`], which is returned too.
fn registry_fixture(dir: &Path) -> (ServeOptions, LiveSources, Arc<FakeClock>) {
    let (co, store) = checkout(dir);
    let cfg = dir.join(".trusty-tools/trusty-mpm/claude-config");
    let proj = cfg.join("projects").join("proj");
    std::fs::create_dir_all(&proj).expect("transcript tree");
    let turn = |id: &str| {
        json!({"type": "assistant", "timestamp": "2026-11-20T11:55:00Z",
               "message": {"id": id, "usage": {"input_tokens": 10, "output_tokens": 5}}})
    };
    let prompt = json!({"type": "user", "timestamp": "2026-11-20T11:50:00Z",
                        "message": {"content": "Task: zz-T09"}});
    let sess1 = format!("{prompt}\n{}\n", turn("m1"));
    std::fs::write(proj.join("sess1.jsonl"), sess1).expect("sess1");
    std::fs::write(proj.join("sess2.jsonl"), format!("{}\n", turn("m2"))).expect("sess2");
    let reg = cfg.join("sessions");
    std::fs::create_dir_all(&reg).expect("registry");
    for sid in ["sess1", "sess2"] {
        let entry = json!({"sessionId": sid, "tmux": "tm-alpha:0.1"});
        std::fs::write(reg.join(format!("{sid}.json")), entry.to_string()).expect("entry");
    }
    let env = env_for(dir);
    let clock = Arc::new(FakeClock::new(REG_NOW));
    let shared: Arc<dyn Clock + Send + Sync> = clock.clone();
    let mut opts = ServeOptions::from_checkout(&co, &store, 7890, &*env).expect("options");
    // `AnnotatingViews` reads `now` from `opts.clock`, the views from `src.clock`.
    opts.clock = Arc::clone(&shared);
    let mut src = LiveSources::from_checkout(&opts, &co, env).expect("sources");
    src.clock = shared;
    (opts, src, clock)
}

/// #13676: `unattr_pct` of an open task on `tm-alpha`. The refresher thread
/// fills the ledger; each round moves the fake clock past the 60 s share
/// cache. The wait is bounded by 10 s of real time.
fn unattr_pct_of_tm_alpha(views: &Arc<dyn Views>, clock: &FakeClock) -> Value {
    let list = r#"[{"id": "T01", "version": 1, "data": {"kind": "task", "status": "open", "title": "synthetic", "session": "tm-alpha"}}]"#;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let out: Value =
            serde_json::from_str(&views.annotate_items(list.to_owned()).expect("annotate"))
                .expect("json list");
        let pct = out[0]["data"]["movement"]["tokens"]["unattr_pct"].clone();
        if !pct.is_null() || Instant::now() >= deadline {
            return pct;
        }
        clock.sleep(Duration::from_secs(61));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn production_views_fill_unattr_pct_from_the_registry() {
    // #13676: the registry maps both Claude sessions to `tm-alpha`, so the
    // item on `tm-alpha` reads `unattr_pct` 50 (35 of 70 units) as the
    // Python server does. Before #13676 the shares were empty: null.
    let dir = tempfile::tempdir().expect("tempdir");
    let (opts, src, clock) = registry_fixture(dir.path());
    let views = production_views(&opts, src).expect("production views");
    assert_eq!(
        unattr_pct_of_tm_alpha(&views, &clock),
        json!(50),
        "movement.tokens.unattr_pct of tm-alpha"
    );
}

#[test]
fn annotate_with_a_registry_runs_no_tmux_or_tm() {
    // #13676: every tmux and tm runner seam of the production views is a
    // recording fake; filling `unattr_pct` from the registry calls none.
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut opts, mut src, clock) = registry_fixture(dir.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let probe: TmuxProbe = Arc::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
        None
    });
    opts.tmux = probe;
    let c = Arc::clone(&calls);
    let pane: PaneTmuxFn = Arc::new(move |_args: &[&str]| {
        c.fetch_add(1, Ordering::SeqCst);
        TmuxRun::Failed
    });
    let c = Arc::clone(&calls);
    let projects: ProjectsTmuxFn = Arc::new(move |_args: &[&str]| {
        c.fetch_add(1, Ordering::SeqCst);
        TmuxOutcome::Failed
    });
    let c = Arc::clone(&calls);
    let tm: KeyRunner = Arc::new(move |_root: &str| {
        c.fetch_add(1, Ordering::SeqCst);
        (None, String::new())
    });
    (src.pane_tmux, src.projects_tmux, src.key_runner) = (pane, projects, tm);
    let views = production_views(&opts, src).expect("production views");
    calls.store(0, Ordering::SeqCst); // count `annotate_items` only
    assert_eq!(
        unattr_pct_of_tm_alpha(&views, &clock),
        json!(50),
        "the registry path ran"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "tmux or tm runner calls");
}
