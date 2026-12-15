//! The production `annotate_items`: [`AnnotatingViews`] over the store-backed
//! [`StoreSteps`] and the `tasks.db` [`MsgsDb`] readers.
//!
//! Why: until #12717 step 4 only test fakes implemented
//! [`Views::annotate_items`], so the [`Annotator`] cost bound (step 2) held on
//! no production path.
//! What: [`AnnotatingViews`] wraps the host's other views and answers
//! `annotate_items` as `annotate_movement(with_projects(docs))`: tm's session
//! projects, then [`Annotator::annotate_items`] on the list it is given and
//! nothing else. [`StoreSteps`] is `store.get("step_progress", id)` on the
//! server's own store; [`MsgsDb`] is the read-only `sqlite3` scan. Every read
//! is read-only. A reader error is a [`ViewError::Failed`] (the route's 500),
//! never an unannotated list.
//! Test: `production_views_read_open_steps_only`,
//! `production_views_fail_closed_on_a_reader_error`,
//! `production_decisions_view_never_enters_movement`,
//! `decisions_poll_adds_no_tasks_db_read` (annotated_tests.rs),
//! `dashboard_serve_fd_count_stays_flat` (tests/dashboard_serve_fd_flat.rs).
//! #13508: [`load_ledger`] opens the transcript token ledger the Python
//! server builds (`task_tokens.TokenLedger(TRANSCRIPT_BASE)`) and
//! [`Refresher`] is its `_token_loop`, stopped and joined on drop;
//! `movement.tokens` reads it.
// #12717: step 4, the production `Views` implementation and store-backed readers.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::annotate::{Annotator, MessageReader, MsgsDb, ReadError, StepReader};
use super::seam::{Attachment, ChatMount, Exchange, OwnRoute, PaneOutcome, ViewError, Views};
use super::{DiskSwr, ServeError, ServeOptions};
use crate::clock::Clock;
use crate::dashboard::store::py::{PyStore, PyStoreError};
use crate::dashboard::views::viz::{tm_session_projects, with_projects};
use crate::pyjson_load::PyValue;
use crate::pyval::dumps;
use crate::tasks::track::annotate::Movement;
use crate::tasks::track::token_ledger::TokenLedger;

/// The token ledger, shared by the views and its refresher thread.
pub type SharedLedger = Arc<Mutex<TokenLedger>>;

/// `task_tokens.TRANSCRIPT_BASE` under the config dir.
const TRANSCRIPT_REL: [&str; 4] = [".trusty-tools", "trusty-mpm", "claude-config", "projects"];
/// The longest one refresh holds the ledger lock (a request waits at most this).
const REFRESH_SLICE: Duration = Duration::from_secs(2);
/// `_token_loop`'s `time.sleep(30)` between full passes.
const REFRESH_PAUSE: Duration = Duration::from_secs(30);
/// The pause between slices while a pass is still catching up.
const CATCH_UP_PAUSE: Duration = Duration::from_millis(50);

/// Why: the Python server's ledger reads `task_tokens.TRANSCRIPT_BASE`; the
/// Rust server must read the same transcripts (#13508).
/// What: a non-empty `TRANSCRIPT_BASE`, else
/// `<config dir>/.trusty-tools/trusty-mpm/claude-config/projects` with the
/// config dir from [`crate::install_paths::config_dir`] over `HOME` (the
/// `task-tokens` verb's default). `Ok(None)` when `HOME` is unset or empty.
/// Test: `transcript_base_follows_the_env_then_home`.
///
/// # Errors
/// The config dir does not resolve (a relative override, a broken
/// `install.toml`).
pub fn transcript_base(env: &dyn Fn(&str) -> Option<String>) -> Result<Option<PathBuf>, String> {
    if let Some(b) = env("TRANSCRIPT_BASE").filter(|b| !b.is_empty()) {
        return Ok(Some(PathBuf::from(b)));
    }
    let Some(home) = env("HOME").filter(|h| !h.is_empty()) else {
        return Ok(None);
    };
    let dir = crate::install_paths::config_dir(Path::new(&home), env).map_err(|e| e.to_string())?;
    Ok(Some(TRANSCRIPT_REL.iter().fold(dir.path, |p, s| p.join(s))))
}

/// Why: a missing transcript tree is "no ledger" (`tokens: null`), but an
/// unreadable one must be told apart from it (#13508).
/// What: `Ok(None)` when `base` does not exist; `Ok(Some(ledger))` over
/// `base` with no state file when it lists; the `read_dir` error otherwise.
/// The ledger starts empty: rows arrive with its first refresh.
/// Test: `open_ledger_tells_missing_from_unreadable`,
/// `a_ledger_without_task_rows_gives_the_zeroed_block`.
///
/// # Errors
/// `base` exists but cannot be listed (not a directory, no permission).
pub fn open_ledger(
    base: &Path,
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
) -> io::Result<Option<TokenLedger>> {
    match std::fs::read_dir(base) {
        Ok(_) => Ok(Some(TokenLedger::new(base, None, clock))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The warn line for a transcript tree that cannot be listed.
fn unreadable(base: &Path, e: &io::Error) -> String {
    format!(
        "dashboard-serve: token ledger {} unreadable: {e}",
        base.display()
    )
}

/// Why: the production server needs the ledger the Python server builds,
/// and a ledger problem must never fail the dashboard (#13508).
/// What: [`transcript_base`] over `env`, then [`open_ledger`] with `clock`;
/// the ledger and the base its [`Refresher`] checks. No base or a missing
/// tree is `None` silently; an unresolvable base or an unreadable tree is
/// `None` with one warn line naming it.
/// Test: `production_views_annotate_with_the_token_ledger` (live_views/tests.rs),
/// `open_ledger_tells_missing_from_unreadable`.
pub fn load_ledger(
    env: &dyn Fn(&str) -> Option<String>,
    clock: Arc<dyn Clock + Send + Sync>,
) -> Option<(SharedLedger, PathBuf)> {
    let base = match transcript_base(env) {
        Ok(b) => b?,
        Err(e) => {
            tracing::warn!("dashboard-serve: token ledger: transcript base: {e}");
            return None;
        }
    };
    match open_ledger(&base, Box::new(move || clock.now_unix())) {
        Ok(led) => led.map(|l| (Arc::new(Mutex::new(l)), base)),
        Err(e) => {
            tracing::warn!("{}", unreadable(&base, &e));
            None
        }
    }
}

/// The refresher's stop flag and the condvar its pause waits on.
type StopSignal = (Mutex<bool>, Condvar);

/// Why: rows reach the ledger only through `refresh`, which the Python
/// server runs on a `token-ledger` thread every 30 s (`_token_loop`); the
/// thread must stop with the server, never outlive it (#13508, rung 5).
/// What: a running `token-ledger` thread. Dropping the [`Refresher`] sets the
/// stop flag, wakes the pause and joins the thread, so the wait is at most
/// one [`REFRESH_SLICE`].
/// Test: `token_ledger_thread_stops_with_the_server`
/// (tests/dashboard_token_ledger_lifecycle.rs),
/// `refresher_survives_a_bad_pass_and_recovers`.
pub struct Refresher {
    stop: Arc<StopSignal>,
    thread: Option<JoinHandle<()>>,
}

impl Refresher {
    /// The production refresher: [`REFRESH_PAUSE`] between full passes.
    ///
    /// # Errors
    /// The thread cannot start.
    pub fn spawn(ledger: &SharedLedger, base: PathBuf) -> io::Result<Self> {
        Self::spawn_every(ledger, base, REFRESH_PAUSE)
    }

    /// Why: a test cannot wait 30 s for a second pass.
    /// What: refreshes `ledger` in [`REFRESH_SLICE`] budgets, so a request
    /// never waits on a whole first scan. A slice that used its budget is
    /// followed by another after [`CATCH_UP_PAUSE`], a full pass by `pause`.
    /// A pass over an unreadable `base` logs one warn line, skips the
    /// refresh (the rows stay) and waits `pause`; the thread keeps running.
    /// Test: `refresher_survives_a_bad_pass_and_recovers`.
    ///
    /// # Errors
    /// The thread cannot start.
    pub fn spawn_every(ledger: &SharedLedger, base: PathBuf, pause: Duration) -> io::Result<Self> {
        let stop: Arc<StopSignal> = Arc::default();
        let (led, flag) = (Arc::clone(ledger), Arc::clone(&stop));
        let thread = std::thread::Builder::new()
            .name("token-ledger".into())
            .spawn(move || refresh_loop(&led, &base, &flag, pause))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    /// True while the thread has not returned.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Refresher {
    fn drop(&mut self) {
        // #13508: stop, wake the pause, join: no thread outlives the views.
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            tracing::warn!("dashboard-serve: token ledger refresher panicked");
        }
    }
}

/// One refresh slice: `Ok(true)` when it used its whole budget, `Err` with
/// the warn line when `base` exists but cannot be listed.
fn refresh_pass(ledger: &SharedLedger, base: &Path) -> Result<bool, String> {
    if let Err(e) = std::fs::read_dir(base)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(unreadable(base, &e));
    }
    let t0 = Instant::now();
    ledger
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .refresh(Some(REFRESH_SLICE));
    Ok(t0.elapsed() > REFRESH_SLICE)
}

fn refresh_loop(ledger: &SharedLedger, base: &Path, stop: &StopSignal, pause: Duration) {
    let (flag, wake) = stop;
    while !*flag.lock().unwrap_or_else(PoisonError::into_inner) {
        let wait = match refresh_pass(ledger, base) {
            Ok(true) => CATCH_UP_PAUSE,
            Ok(false) => pause,
            Err(line) => {
                tracing::warn!("{line}");
                pause
            }
        };
        let held = flag.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            wake.wait_timeout_while(held, wait, |stopped| !*stopped)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

/// [`StepReader`] over the server's document store: `step_progress/<id>`.
pub struct StoreSteps(Arc<PyStore>);

impl StoreSteps {
    /// Opens the store `opts` names, the one the server's routes read.
    ///
    /// # Errors
    /// The store cannot open.
    pub fn open(opts: &ServeOptions) -> Result<Self, ServeError> {
        Ok(Self(Arc::new(super::api::open_store(opts)?)))
    }
}

impl StepReader for StoreSteps {
    fn step_progress(&self, id: &str) -> Result<Option<Value>, ReadError> {
        let coll = PyValue::Str("step_progress".into());
        // #12717: `PyStore::get` only reads; a missing doc is `NotFound`.
        let doc = match self.0.get(&coll, &PyValue::Str(id.to_owned())) {
            Ok(d) => d,
            Err(PyStoreError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(ReadError(e.to_string())),
        };
        serde_json::from_str(&dumps(&doc.data, None, true))
            .map(Some)
            .map_err(|e| ReadError(format!("step_progress/{id}: {e}")))
    }
}

/// Why: the production [`Views`]: the items list's `annotate_items` at the
/// #12717 cost, with every other view left to the host.
/// What: delegates each [`Views`] method to `inner` except
/// `annotate_items`, which runs `with_projects` over tm's session list under
/// `mpm_root`, then [`Annotator::annotate_items`] on the given (already
/// view-filtered) list at the clock's `now`, with the token ledger
/// [`Self::with_tokens`] set (none by default: `movement.tokens` is null).
/// The [`Movement`] sits behind a lock: one annotate at a time; a list with
/// no open task never enters it, so other views leave the tasks view's
/// movement cache as it was.
/// Test: `production_views_read_open_steps_only`,
/// `production_views_fail_closed_on_a_reader_error`,
/// `production_decisions_view_never_enters_movement`,
/// `decisions_poll_adds_no_tasks_db_read`, `no_ledger_keeps_tokens_null`.
pub struct AnnotatingViews<S, M> {
    inner: Arc<dyn Views>,
    annotator: Annotator<S, M>,
    movement: Mutex<Movement>,
    mpm_root: PathBuf,
    clock: Arc<dyn Clock + Send + Sync>,
    tokens: Option<SharedLedger>,
    /// #13508: the ledger's thread; dropped (stopped, joined) with the views.
    refresher: Option<Refresher>,
}

impl AnnotatingViews<StoreSteps, MsgsDb> {
    /// The store-backed annotation: steps from the store `opts` names, the
    /// messages scan over `tasks_db`, `opts.clock` for `now`.
    ///
    /// # Errors
    /// The store cannot open.
    pub fn open(
        inner: Arc<dyn Views>,
        opts: &ServeOptions,
        tasks_db: PathBuf,
        movement: Movement,
        mpm_root: PathBuf,
    ) -> Result<Self, ServeError> {
        let annotator = Annotator::new(StoreSteps::open(opts)?, MsgsDb(tasks_db));
        Ok(Self::new(
            inner,
            annotator,
            movement,
            mpm_root,
            Arc::clone(&opts.clock),
        ))
    }
}

impl<S: StepReader, M: MessageReader> AnnotatingViews<S, M> {
    /// The views over `annotator`'s readers.
    pub fn new(
        inner: Arc<dyn Views>,
        annotator: Annotator<S, M>,
        movement: Movement,
        mpm_root: PathBuf,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Self {
        Self {
            inner,
            annotator,
            movement: Mutex::new(movement),
            mpm_root,
            clock,
            tokens: None,
            refresher: None,
        }
    }

    /// Why: `movement.tokens` comes from the token ledger (#13508).
    /// What: the views reading `ledger` on every annotate; `None` keeps
    /// `movement.tokens` null, as the Python server without a ledger.
    /// Test: `a_ledger_without_task_rows_gives_the_zeroed_block`,
    /// `ledger_rows_populate_the_tokens_block`.
    #[must_use]
    pub fn with_tokens(mut self, ledger: Option<SharedLedger>) -> Self {
        self.tokens = ledger;
        self
    }

    /// The views owning `refresher`: dropping them stops and joins its thread.
    #[must_use]
    pub fn with_refresher(mut self, refresher: Option<Refresher>) -> Self {
        self.refresher = refresher;
        self
    }
}

/// An annotate failure as the route's 500.
fn failed<E: std::fmt::Display>(e: E) -> ViewError {
    ViewError::Failed(format!("annotate items: {e}"))
}

impl<S: StepReader, M: MessageReader> Views for AnnotatingViews<S, M> {
    fn annotate_items(&self, docs: String) -> Result<String, ViewError> {
        let listed = tm_session_projects(&self.mpm_root);
        let docs = with_projects(&docs, &listed).map_err(failed)?;
        let now = self.clock.now_unix();
        let mut movement = self.movement.lock().unwrap_or_else(PoisonError::into_inner);
        // #13508: the ledger the refresher fills; none keeps `tokens: null`.
        let tokens = self
            .tokens
            .as_ref()
            .map(|l| l.lock().unwrap_or_else(PoisonError::into_inner));
        self.annotator
            .annotate_items(&mut movement, &docs, now, tokens.as_deref())
            .map_err(failed)
    }

    fn il(&self) -> Result<String, ViewError> {
        self.inner.il()
    }
    fn architect_ctx(&self, projects_dir: &Path, root: Option<&str>) -> Result<String, ViewError> {
        self.inner.architect_ctx(projects_dir, root)
    }
    fn pane(&self, session: &str, lines: Option<&str>) -> Result<PaneOutcome, ViewError> {
        self.inner.pane(session, lines)
    }
    fn fleet_il(&self, sessions: &str) -> Result<String, ViewError> {
        self.inner.fleet_il(sessions)
    }
    fn projects(&self, session_ids: &str) -> Result<String, ViewError> {
        self.inner.projects(session_ids)
    }
    fn key_names(&self, refresh: bool) -> Result<String, ViewError> {
        self.inner.key_names(refresh)
    }
    fn cli_profiles(&self, refresh: bool) -> Result<Result<String, String>, ViewError> {
        self.inner.cli_profiles(refresh)
    }
    fn build(&self, days: i64) -> Result<String, ViewError> {
        self.inner.build(days)
    }
    fn build_items(&self) -> Result<String, ViewError> {
        self.inner.build_items()
    }
    fn cancel_run(&self, repo: &str, run_id: &str) -> (bool, String) {
        self.inner.cancel_run(repo, run_id)
    }
    fn write_refusal(
        &self,
        method: &str,
        verb: &str,
        header: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(u16, String, String)> {
        self.inner.write_refusal(method, verb, header)
    }
    fn tasks_stream(&self, since: Option<f64>) -> Result<String, ViewError> {
        self.inner.tasks_stream(since)
    }
    fn tasks(&self, days: i64) -> Result<String, ViewError> {
        self.inner.tasks(days)
    }
    fn viz(&self, cache: &DiskSwr, days: i64) -> Result<String, ViewError> {
        self.inner.viz(cache, days)
    }
    fn media_rows(&self, want: &[String]) -> Result<String, ViewError> {
        self.inner.media_rows(want)
    }
    fn brief_rows(&self) -> Result<String, ViewError> {
        self.inner.brief_rows()
    }
    fn resolve_media(&self, project: &str, segs: &[String]) -> Option<(PathBuf, String)> {
        self.inner.resolve_media(project, segs)
    }
    fn archive_roots(&self, project: &str, rel: &[String]) -> Vec<PathBuf> {
        self.inner.archive_roots(project, rel)
    }
    fn archive_media(&self, id: &str) -> Result<String, ViewError> {
        self.inner.archive_media(id)
    }
    fn doc_sync(&self, real: &Path, refresh: bool) -> Result<Option<String>, ViewError> {
        self.inner.doc_sync(real, refresh)
    }
    fn attachment(&self, item: &str, name: &str) -> Result<Attachment, ViewError> {
        self.inner.attachment(item, name)
    }
    fn attach_max_bytes(&self) -> u64 {
        self.inner.attach_max_bytes()
    }
    fn attach_upload(
        &self,
        item: &str,
        name: &str,
        body: &[u8],
        actor: &str,
    ) -> Result<String, ViewError> {
        self.inner.attach_upload(item, name, body, actor)
    }
    fn check_updates(&self, item: &str) -> Result<String, ViewError> {
        self.inner.check_updates(item)
    }
    fn handle(&self, route: OwnRoute, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
        self.inner.handle(route, parts, ex)
    }
    fn chat(&self) -> Option<&dyn ChatMount> {
        self.inner.chat()
    }
    fn features(&self) -> Vec<(&'static str, bool)> {
        self.inner.features()
    }
}

#[cfg(test)]
#[path = "annotated_tests.rs"]
mod tests;
