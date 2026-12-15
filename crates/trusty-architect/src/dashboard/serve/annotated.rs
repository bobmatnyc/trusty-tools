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
// #12717: step 4, the production `Views` implementation and store-backed readers.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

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
/// view-filtered) list at the clock's `now`, with no token ledger. The
/// [`Movement`] sits behind a lock: one annotate at a time; a list with no
/// open task never enters it, so other views leave the tasks view's
/// movement cache as it was.
/// Test: `production_views_read_open_steps_only`,
/// `production_views_fail_closed_on_a_reader_error`,
/// `production_decisions_view_never_enters_movement`,
/// `decisions_poll_adds_no_tasks_db_read`.
pub struct AnnotatingViews<S, M> {
    inner: Arc<dyn Views>,
    annotator: Annotator<S, M>,
    movement: Mutex<Movement>,
    mpm_root: PathBuf,
    clock: Arc<dyn Clock + Send + Sync>,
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
        }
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
        self.annotator
            .annotate_items(&mut movement, &docs, now, None)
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
