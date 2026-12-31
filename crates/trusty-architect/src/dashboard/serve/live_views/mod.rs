//! The production [`Views`]: [`LiveViews`], its sources, and [`production`].
//!
//! Why: until #12717 PR1 only test fakes implemented [`Views`], so no
//! production [`Dashboard`] could be built; the console mount (PR3) needs one.
//! What: [`LiveViews`] answers each [`Views`] method by calling the existing
//! view and handler functions (`dashboard::views::*`, `dashboard::pyattach`,
//! `build::gh_cancel`) over [`LiveSources`]. [`ServeOptions::from_checkout`]
//! and [`LiveSources::from_checkout`] fill both from an Architect checkout
//! and a store root ([`checkout`]); [`production`] wraps [`LiveViews`] in
//! [`AnnotatingViews`] with the transcript token ledger (#13508). A view failure is a
//! [`ViewError::Failed`] (the route's 500), never a partial body.
//! PR3a-1 serves `key_names` ([`keynames`]), `cli_profiles` ([`cliprof`]) and
//! `features` (the page's tab flags), and keeps `doc_sync` read-only.
//! PR3a-2 serves `build` and `build_items` ([`build_inputs`]) and
//! `media_rows` and `brief_rows` ([`brief_list`]).
//! PR3b ports the write guard ([`csrf`]) and serves the `Add`, `Remind` and
//! `Lifecycle` own routes behind it ([`writes`]); the lifecycle's context
//! comes from [`LiveSources::lifecycle_ctx`], and `features` turns
//! `project_lifecycle` on.
//! PR3c-1 serves the build cancel behind the guard ([`own::write_refusal`]),
//! `/api/share` ([`share`]) and `archive_media` ([`media_write`]).
//! Deferred to PR3 (cutover), each marked `// #12717: deferred to PR3
//! (cutover)`: `check_updates` (the route
//! table's 404 `no such path`), `doc_sync`'s refresh (`{"share": false}`, the server's
//! answer without the share sidecar), and the `Secrets` own route (404).
//! Test: `live_views_match_the_view_goldens`,
//! `live_views_match_the_view_goldens_through_the_on_disk_store`,
//! `live_views_reader_failure_is_a_500_with_no_partial_body`,
//! `production_refuses_a_missing_store_root`
//! (tests/dashboard_live_views_parity.rs),
//! `live_views_tasks_without_sqlite3_is_a_500`
//! (tests/dashboard_live_views_no_sqlite.rs),
//! `dashboard_serve_fd_count_stays_flat` (tests/dashboard_serve_fd_flat.rs),
//! `build_view_matches_the_python_golden`, `brief_rows_match_the_python_golden`
//! (tests/dashboard_live_views_pr3a2.rs), `session_token_is_stable_per_instance`
//! (tests/dashboard_writes_pr3b.rs), and the unit tests in `tests.rs`.
// #12717: PR1, production `Views` and a `Dashboard` builder.

mod brief_list; // #12717: PR3a-2, `list_briefs` and the brief and media rows
mod build_inputs; // #12717: PR3a-2, the Build view's reads
mod checkout;
mod cliprof;
mod csrf; // #12717: PR3b, the write guard and the per-launch token
mod keynames;
mod media_write; // #12717: PR3c-1, `POST /api/media-archive/<id>`
mod own;
mod reads;
mod share; // #12717: PR3c-1, `/api/share`
mod shares; // #13676: the token shares and session names of `Movement`
pub mod tailnet; // #12717: PR3a-1, the tailnet guard names
#[cfg(test)]
mod tests;
mod writes; // #12717: PR3b, add, remind and the project lifecycle

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::annotated::{AnnotatingViews, Refresher, load_ledger_at};
use super::seam::{Attachment, Exchange, OwnRoute, PaneOutcome, ViewError, Views};
use super::{Dashboard, DiskSwr, ProjectsFn, ServeError, ServeOptions};
use crate::architect_config::ConfigError;
use crate::build::GhDirs;
use crate::clock::Clock;
use crate::dashboard::store::py::PyStore;
use crate::dashboard::views::il::{IlInputs, discover};
use crate::dashboard::views::pane::{PaneCache, TmuxRun};
use crate::dashboard::views::projects::{ProjectsSources, ProjectsView, TmuxOutcome};
use crate::dashboard::views::tasks::TitleCache;
use crate::dashboard::views::viz::DocStore;
use crate::dashboard::views::{ViewsError, viz};
use crate::lifecycle::Row;
use crate::lifecycle::dashboard::{CtxFactory, Lifecycle};
use crate::tasks::track::annotate::{Movement, MovementInputs};
use crate::tasks::track::event_store::{EventStore, Ledgers};
use crate::tasks::track::token_ledger::TokenLedger;

pub use build_inputs::{BuildInputError, BuildSources, RunFn};
pub use checkout::{StoreDocs, load_projects};
pub use cliprof::{CHECK_TTL_S, CliProfiles, CliSources};
pub use keynames::{KeyNames, KeyRunner, system_runner as key_runner};

/// An environment lookup the views read (`os.environ.get`).
pub type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// `registered_projects()`: tm's registered projects.
pub type RegistryFn = Arc<dyn Fn() -> Result<Vec<Row>, ViewsError> + Send + Sync>;
/// `project_lifecycle.load_state()["projects"]`, in file order.
pub type LifecycleFn = Arc<dyn Fn() -> Result<Vec<(String, Value)>, ViewsError> + Send + Sync>;
/// The pane view's tmux runner (`dashboard_pane`).
pub type PaneTmuxFn = Arc<dyn Fn(&[&str]) -> TmuxRun + Send + Sync>;
/// The Projects view's tmux runner (`dashboard_projects`).
pub type ProjectsTmuxFn = Arc<dyn Fn(&[&str]) -> TmuxOutcome + Send + Sync>;

/// Why the production dashboard could not be built.
#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    /// The store root is missing or not a directory.
    #[error("store root is not a directory: {}", .0.display())]
    MissingStoreRoot(PathBuf),
    /// The checkout has no `templates/dashboard/index.html`.
    #[error("dashboard page not found: {}", .0.display())]
    MissingPage(PathBuf),
    /// `local/architect.json` or `local/rig.json` is unusable.
    #[error("instance config: {0}")]
    Config(#[from] ConfigError),
    /// The store or the handler could not be opened.
    #[error(transparent)]
    Serve(#[from] ServeError),
}

/// Everything [`LiveViews`] reads besides [`ServeOptions`]; no field has a
/// default. [`LiveSources::from_checkout`] fills it for production.
#[derive(Clone)]
pub struct LiveSources {
    /// The Architect checkout (`ds.REPO`); its encoded path names the
    /// Architect's own transcript directory.
    pub architect_root: PathBuf,
    /// `local/il-schedule.json`.
    pub il_schedule: PathBuf,
    /// The Architect's IL project (`local/il`).
    pub architect_il: PathBuf,
    /// `dashboard_il.architect_session()`.
    pub architect_session: String,
    /// `local/cache/tasks.db`.
    pub tasks_db: PathBuf,
    /// The watched checkouts root (`REPOS_ROOT`, the config's `projects_root`).
    pub repos_root: PathBuf,
    /// `local/usage/token-hourly.jsonl`.
    pub token_file: PathBuf,
    /// The briefs archive root (`brief_views.archive_root()`).
    pub archive_root: String,
    /// tm's root (`mpm_root()`): `session-manager/sessions.json`.
    pub mpm_root: PathBuf,
    /// The home directory the Projects view measures from.
    pub home: String,
    /// The dashboard store as the views read it.
    pub docs: Arc<dyn DocStore>,
    /// `registered_projects()`.
    pub registry: RegistryFn,
    /// The project lifecycle state.
    pub lifecycle: LifecycleFn,
    /// The pane view's tmux runner.
    pub pane_tmux: PaneTmuxFn,
    /// The Projects view's tmux runner.
    pub projects_tmux: ProjectsTmuxFn,
    /// `time.time()` for every view.
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// The environment (`DASH_ATTACH_MAX_MB`).
    pub env: EnvFn,
    /// The gh config directory per repo owner (`gh run cancel`).
    pub gh_dirs: GhDirs,
    /// `tm secrets list` per project (the key-names view).
    pub key_runner: KeyRunner,
    /// The CLI Profiles view's inputs.
    pub cli: CliSources,
    /// The Build view's rig and runners.
    pub build: BuildSources,
    /// A fresh project lifecycle context per plan or run (#12717 PR3b).
    pub lifecycle_ctx: CtxFactory,
}

/// Why: the production [`Views`] the console mount serves (#12717 PR1).
/// What: one field per piece of server state a view call needs: the
/// sources, the page's project allowlist and inbox, the store the
/// attachment calls use, and the caches the Python server kept (the pane
/// capture cache, the tasks stream's column titles, the Projects view).
/// `Send + Sync`: one value serves concurrent requests.
/// Test: `live_views_match_the_view_goldens`,
/// `live_views_reader_failure_is_a_500_with_no_partial_body`.
pub struct LiveViews {
    src: LiveSources,
    projects: ProjectsFn,
    inbox: PathBuf,
    architect: bool,
    items: Arc<PyStore>,
    pane_cache: PaneCache,
    titles: Mutex<TitleCache>,
    projects_view: Arc<ProjectsView>,
    key_names: KeyNames,
    cli_profiles: CliProfiles,
    build_view: build_inputs::BuildView,
    briefs: brief_list::BriefView,
    csrf: csrf::Csrf,
    lifecycle: Lifecycle,
    site: own::GuardSite,       // #12717: PR3c-1, the cancel's guard
    share: share::ShareSources, // #12717: PR3c-1
}

impl LiveViews {
    /// The views over `src`, with the allowlist, inbox, mode and store `opts` names.
    ///
    /// # Errors
    /// The store `opts` names cannot open.
    pub fn new(opts: &ServeOptions, src: LiveSources) -> Result<Self, LiveError> {
        let items = Arc::new(super::api::open_store(opts)?);
        let projects_view = Arc::new(ProjectsView::new(projects_sources(&src, &opts.projects)));
        // #12717: PR3b, a finished run refreshes the Projects view (`on_done`).
        let pv = Arc::clone(&projects_view);
        let lifecycle = Lifecycle::new(
            Arc::clone(&src.lifecycle_ctx),
            Arc::new(move || pv.invalidate()),
        );
        let key_names = KeyNames::new(Arc::clone(&src.key_runner), Arc::clone(&src.clock));
        let cli_profiles = CliProfiles::new(src.cli.clone(), Arc::clone(&src.clock));
        let build_view =
            build_inputs::BuildView::new(src.build.clone(), opts, Arc::clone(&src.clock))?;
        let briefs = brief_list::BriefView::new(opts)?;
        let share = share::ShareSources::new(opts, &src)?;
        Ok(Self {
            projects: Arc::clone(&opts.projects),
            inbox: opts.inbox.clone(),
            architect: opts.architect(),
            items,
            pane_cache: PaneCache::default(),
            titles: Mutex::new(TitleCache::default()),
            projects_view,
            key_names,
            cli_profiles,
            build_view,
            briefs,
            csrf: csrf::Csrf::generate(),
            lifecycle,
            site: own::GuardSite::new(opts),
            share,
            src,
        })
    }

    /// The allowlist as `(name, root)` text pairs, in order.
    fn project_pairs(&self) -> Vec<(String, String)> {
        pairs(&self.projects)
    }

    /// The IL view's inputs (`server.projects()`, the schedule, the IL, the session).
    fn il_inputs(&self) -> IlInputs {
        il_inputs(&self.projects, &self.src)
    }

    /// `time.time()`.
    fn now(&self) -> f64 {
        self.src.clock.now_unix()
    }
}

/// `projects()` as text pairs.
fn pairs(projects: &ProjectsFn) -> Vec<(String, String)> {
    projects()
        .into_iter()
        .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
        .collect()
}

fn il_inputs(projects: &ProjectsFn, src: &LiveSources) -> IlInputs {
    IlInputs {
        projects: pairs(projects).into_iter().collect::<BTreeMap<_, _>>(),
        schedule: src.il_schedule.to_string_lossy().into_owned(),
        architect_il: Some(src.architect_il.to_string_lossy().into_owned()),
        architect_session: src.architect_session.clone(),
    }
}

/// `dashboard_projects.ProjectsView(registered_projects, server.projects)`.
fn projects_sources(src: &LiveSources, projects: &ProjectsFn) -> ProjectsSources {
    let (registry, lifecycle) = (Arc::clone(&src.registry), Arc::clone(&src.lifecycle));
    let (tmux, clock) = (Arc::clone(&src.projects_tmux), Arc::clone(&src.clock));
    let allow = Arc::clone(projects);
    ProjectsSources {
        registry: Box::new(move || registry()),
        allow: Box::new(move || pairs(&allow)),
        tmux: Box::new(move |args: &[&str]| tmux(args)),
        lifecycle: Box::new(move || lifecycle()),
        clock: Box::new(move || clock.now_unix()),
        home: src.home.clone(),
    }
}

/// A view exception as the server's last-resort 500.
fn failed(e: &ViewsError) -> ViewError {
    ViewError::Failed(e.to_string())
}

/// #12717: deferred to PR3 (cutover): the route table's own 404.
fn deferred() -> ViewError {
    ViewError::Store {
        status: 404,
        code: "not_found".into(),
        message: "no such path".into(),
    }
}

impl Views for LiveViews {
    fn il(&self) -> Result<String, ViewError> {
        Ok(crate::dashboard::views::il::il(
            &self.il_inputs(),
            self.now(),
        ))
    }
    fn architect_ctx(&self, projects_dir: &Path, root: Option<&str>) -> Result<String, ViewError> {
        crate::dashboard::views::archctx::architect_ctx(&projects_dir.to_string_lossy(), root)
            .map_err(|e| failed(&e))
    }
    fn pane(&self, session: &str, lines: Option<&str>) -> Result<PaneOutcome, ViewError> {
        reads::pane(self, session, lines)
    }
    fn fleet_il(&self, sessions: &str) -> Result<String, ViewError> {
        crate::dashboard::views::il::fleet_il(&self.il_inputs(), self.now(), sessions)
            .map_err(|e| failed(&e))
    }
    fn projects(&self, session_ids: &str) -> Result<String, ViewError> {
        self.projects_view.get(session_ids).map_err(|e| failed(&e))
    }
    fn key_names(&self, refresh: bool) -> Result<String, ViewError> {
        // #12717: PR3a-1, `dashboard_keynames` over the Projects view's rows.
        self.key_names
            .get(&|| self.projects_view.get("{}"), refresh)
            .map_err(|e| failed(&e))
    }
    fn cli_profiles(&self, refresh: bool) -> Result<Result<String, String>, ViewError> {
        // #12717: PR3a-1, `cli_profiles.snapshot` over `SnapshotCache`.
        self.cli_profiles.get(refresh)
    }
    fn features(&self) -> Vec<(&'static str, bool)> {
        // #12717: PR3a-1, `dashboard_http.features()` for what this build
        // serves: the Secrets routes still answer 404, so the page drops
        // their tab (owner ruling Q1: Secrets stays off); the CLI Profiles
        // view is served. PR3b serves the project lifecycle routes.
        vec![
            ("secrets", false),
            ("cli_profiles", true),
            ("project_lifecycle", true),
        ]
    }
    fn build(&self, days: i64) -> Result<String, ViewError> {
        // #12717: PR3a-2, `dashboard_build.build` with `build_context.read`.
        self.build_view
            .build(self, days)
            .map_err(|e| ViewError::Failed(e.to_string()))
    }
    fn build_items(&self) -> Result<String, ViewError> {
        // #12717: PR3a-2, the cancel lookup `build(now, 7)["items"]`.
        self.build_view
            .items(self)
            .map_err(|e| ViewError::Failed(e.to_string()))
    }
    fn cancel_run(&self, repo: &str, run_id: &str) -> (bool, String) {
        crate::build::gh_cancel(repo, run_id, &self.src.gh_dirs)
    }
    fn write_refusal(
        &self,
        method: &str,
        verb: &str,
        header: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(u16, String, String)> {
        own::write_refusal(self, method, verb, header)
    }
    fn tasks_stream(&self, since: Option<f64>) -> Result<String, ViewError> {
        reads::tasks_stream(self, since)
    }
    fn tasks(&self, days: i64) -> Result<String, ViewError> {
        reads::tasks(self, days)
    }
    fn viz(&self, cache: &DiskSwr, days: i64) -> Result<String, ViewError> {
        reads::viz(self, cache, days)
    }
    fn annotate_items(&self, docs: String) -> Result<String, ViewError> {
        // `dashboard_viz.with_projects`; [`AnnotatingViews`] adds the movement.
        let listed = viz::tm_session_projects(&self.src.mpm_root);
        viz::with_projects(&docs, &listed).map_err(|e| failed(&e))
    }
    fn annotate_inputs(&self) -> Option<Vec<PathBuf>> {
        Some(viz::tm_session_project_inputs(&self.src.mpm_root))
    }
    fn media_rows(&self, want: &[String]) -> Result<String, ViewError> {
        // #12717: PR3a-2, over `list_briefs` so the id sync sees the brief keys.
        self.briefs.media_rows(self, want).map_err(|e| failed(&e))
    }
    fn brief_rows(&self) -> Result<String, ViewError> {
        // #12717: PR3a-2, `_brief_rows` over `list_briefs`.
        self.briefs.brief_rows(self).map_err(|e| failed(&e))
    }
    fn resolve_media(&self, project: &str, segs: &[String]) -> Option<(PathBuf, String)> {
        reads::resolve_media(self, project, segs)
    }
    fn archive_roots(&self, project: &str, rel: &[String]) -> Vec<PathBuf> {
        crate::dashboard::views::briefs::project_roots(
            &self.project_pairs(),
            project,
            rel,
            &self.src.archive_root,
        )
        .into_iter()
        .skip(1)
        .map(PathBuf::from)
        .collect()
    }
    fn archive_media(&self, id: &str) -> Result<String, ViewError> {
        // #12717: PR3c-1, `dashboard_media.archive_media`.
        media_write::archive(self, id)
    }
    fn doc_sync(&self, _real: &Path, _refresh: bool) -> Result<Option<String>, ViewError> {
        // #12717: PR3a-1 (owner ruling Q4): doc sync stays read-only. The
        // server's answer without the share sidecar is `{"share": false}`,
        // and `refresh=1` starts nothing: it gets the same answer.
        Ok(None)
    }
    fn attachment(&self, item: &str, name: &str) -> Result<Attachment, ViewError> {
        reads::attachment(self, item, name)
    }
    fn attach_max_bytes(&self) -> u64 {
        let env = |k: &str| (self.src.env)(k);
        crate::dashboard::pyattach::max_bytes(&env)
    }
    fn attach_upload(
        &self,
        item: &str,
        name: &str,
        body: &[u8],
        actor: &str,
    ) -> Result<String, ViewError> {
        reads::attach_upload(self, item, name, body, actor)
    }
    fn check_updates(&self, _item: &str) -> Result<String, ViewError> {
        // #12717: deferred to PR3 (cutover): `dashboard_updates.check_item` is not ported.
        Err(deferred())
    }
    fn handle(&self, route: OwnRoute, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
        own::handle(self, route, parts, ex)
    }
}

/// Why: the items list's annotation needs the IL ledgers and `tasks.db`
/// the production views read (#12717 step 4).
/// What: [`AnnotatingViews::open`] over `live`, with the ledgers from
/// `dashboard_il.discover` (`task_movement.ledger_dirs`), `tasks.db` and tm's
/// root from `src`, and the token ledger [`load_ledger_at`] opens over
/// `src.env`, its state kept in `src.architect_root`'s own dashboard store,
/// refreshed by a [`Refresher`] the views own (stopped and
/// joined when they drop). `names` is the session registry under
/// `src.env`, `shares` its 60 s cached fold of the ledger's 7-day
/// session share (`shares.rs`); `on_adjust` stays empty.
/// Test: `dashboard_serve_fd_count_stays_flat`,
/// `production_views_annotate_with_the_token_ledger`,
/// `production_views_fill_unattr_pct_from_the_registry`.
///
/// # Errors
/// The store `opts` names cannot open.
pub fn production_views(
    opts: &ServeOptions,
    src: LiveSources,
) -> Result<Arc<dyn Views>, LiveError> {
    let clock = Arc::clone(&src.clock);
    let tick = move || -> Box<dyn Fn() -> f64 + Send + Sync> {
        let c = Arc::clone(&clock);
        Box::new(move || c.now_unix())
    };
    let (projects, ledger_src) = (Arc::clone(&opts.projects), src.clone());
    let ledgers: Ledgers = Box::new(move || {
        discover(&il_inputs(&projects, &ledger_src))
            .into_iter()
            .map(|m| {
                let dir = Path::new(&m.state_path)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                (m.session, dir)
            })
            .collect()
    });
    // #13508: `movement.tokens` from the transcript ledger the Python server
    // builds; only an unresolvable transcript base leaves `tokens: null`.
    // The state survives a restart, in the Rust-owned store.
    let tokens = load_ledger_at(
        &*src.env,
        Arc::clone(&src.clock),
        Some(src.architect_root.as_path()),
    );
    // #13676: `token_shares` and `token_watch.session_names`, from the registry.
    let cache = Arc::new(shares::ShareCache::new(shares::registry_dir(&*src.env)));
    let (for_shares, for_names) = (Arc::clone(&cache), Arc::clone(&cache));
    let movement = Movement::new(
        EventStore::new(&opts.inbox, ledgers, tick()),
        MovementInputs {
            events_db: src.tasks_db.clone(),
            shares: Box::new(move || for_shares.shares()),
            names: Box::new(move || for_names.names()),
            on_adjust: None,
        },
        tick(),
    );
    let (tasks_db, mpm_root) = (src.tasks_db.clone(), src.mpm_root.clone());
    let live: Arc<dyn Views> = Arc::new(LiveViews::new(opts, src)?);
    let views = AnnotatingViews::open(live, opts, tasks_db, movement, mpm_root)?;
    let views = match tokens {
        None => views,
        Some((led, base)) => {
            // #13508: the views own the thread, so dropping them stops it.
            let refresher = Refresher::spawn(&led, base)
                .inspect_err(|e| {
                    tracing::warn!("dashboard-serve: token ledger refresher did not start: {e}");
                })
                .ok();
            views
                .with_tokens(Some(led))
                .with_refresher(refresher)
                .with_ledger_hook(Box::new(move |l: &TokenLedger, now: f64| {
                    cache.offer(l, now)
                }))
        }
    };
    Ok(Arc::new(views))
}

/// Why: one call builds the production dashboard the console mounts (#12717).
/// What: [`ServeOptions::from_checkout`], [`LiveSources::from_checkout`]
/// with the process environment, [`production_views`] (with the token ledger),
/// then [`Dashboard::new`]. Nothing is read before the store root is checked.
/// Test: `production_refuses_a_missing_store_root`.
///
/// # Errors
/// [`LiveError`]: a missing store root or page, an unusable instance
/// config, or a store that cannot open.
pub fn production(checkout: &Path, store_root: &Path, port: u16) -> Result<Dashboard, LiveError> {
    let env: EnvFn = Arc::new(|k: &str| std::env::var(k).ok());
    let opts = ServeOptions::from_checkout(checkout, store_root, port, &*env)?;
    let src = LiveSources::from_checkout(&opts, checkout, Arc::clone(&env))?;
    let views = production_views(&opts, src)?;
    Ok(Dashboard::new(opts, views)?)
}
