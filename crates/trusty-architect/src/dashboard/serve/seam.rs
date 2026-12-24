//! The view-dispatch seam: every call the server makes into a view module
//! (W4b) or a script outside this slice.
//!
//! Why: the server port (#12302) lands before the W4b views (#12299) and
//! several W3 pieces. The server must still route, guard,
//! cache and frame their answers, so it calls them through one trait that
//! takes its inputs explicitly and keeps no globals.
//! What: [`Views`] has one method per in-process view call of
//! `dashboard-serve.py` (`dashboard_il`, `dashboard_pane`,
//! `dashboard_projects`, `dashboard_keynames`, `cli_profiles`, `dashboard_build`,
//! `dashboard_tasks`, `dashboard_viz`, `dashboard_media`, `brief_views`, `share_sync`,
//! `dashboard_attach`, `dashboard_updates`, `dashboard_archctx`, the
//! `dashboard_secrets` write guard and `gh run cancel`). A view returns the
//! JSON text Python's `json.dumps` would give for its result. The handlers
//! that write their own response (`dashboard_secrets`, `_lifecycle`,
//! `_add`, `_remind`, `_share`, `_alerts`) get an [`Exchange`], the request
//! and response handle. [`ChatMount`] is the optional `--chat` mount.
//! Test: the fake views in `tests/dashboard_serve_parity.rs`.

use std::io;
use std::path::{Path, PathBuf};

use super::DiskSwr;

/// A view's failure, mapped to the status Python's handler gives it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ViewError {
    /// A `dashboard_store.StoreError` (or subclass) the view raised:
    /// answered with its own status and code.
    #[error("{message}")]
    Store {
        /// HTTP status.
        status: u16,
        /// Error code.
        code: String,
        /// `str(e)`.
        message: String,
    },
    /// Any other exception: the server's last-resort 500.
    #[error("{0}")]
    Failed(String),
}

/// `dashboard_pane.capture`'s outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneOutcome {
    /// `("not_found", _)`: 404.
    NotFound,
    /// `("unavailable", message)`: 503.
    Unavailable(String),
    /// `("ok", body)`: 200 with this JSON text.
    Body(String),
}

/// One recorded attachment file (`dashboard_attach.serve_file`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// File bytes.
    pub data: Vec<u8>,
    /// Content type when shown inline.
    pub ctype: String,
    /// Inline (true) or a download.
    pub inline: bool,
}

/// The handlers that write their own response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnRoute {
    /// `/api/secrets/...` (`dashboard_secrets.handle`).
    Secrets,
    /// `/api/projects/<verb>` (`dashboard_lifecycle.handle`).
    Lifecycle,
    /// `POST /api/add` (`dashboard_add.handle`).
    Add,
    /// `POST /api/remind` (`dashboard_remind.handle`).
    Remind,
    /// `/api/alerts` (`dashboard_alerts.handle`).
    Alerts,
    /// `/api/share` (`dashboard_share.handle`).
    Share,
}

/// The request and response handle a writing handler gets (the Python
/// `handler` object): headers, query, body, and `_send` / `_err`.
pub trait Exchange {
    /// `handler.command`.
    fn method(&self) -> &str;
    /// The first value of a request header (case-insensitive name).
    fn header(&self, name: &str) -> Option<&str>;
    /// `parse_qs(url.query)`.
    fn query(&self) -> &[(String, Vec<String>)];
    /// The port of the page's own origin ([`super::ServeOptions::port`]).
    fn port(&self) -> u16;
    /// The tailnet guard names.
    fn tailnet_names(&self) -> &[String];
    /// Reads up to `n` body bytes.
    ///
    /// # Errors
    /// The body read failed.
    fn read_body(&mut self, n: usize) -> io::Result<Vec<u8>>;
    /// `_send(status, payload)` with `json` already dumped.
    ///
    /// # Errors
    /// The response write failed.
    fn send_json(&mut self, status: u16, json: &str) -> io::Result<()>;
    /// `_err(status, code, message)`.
    ///
    /// # Errors
    /// The response write failed.
    fn err(&mut self, status: u16, code: &str, message: &str) -> io::Result<()>;
}

/// The `--chat` mount (`dashboard_chat.ChatMount`).
pub trait ChatMount: Send + Sync {
    /// `chat.handle(handler)`: true when it answered the request.
    ///
    /// # Errors
    /// The response write failed.
    fn handle(&self, ex: &mut dyn Exchange, path: &str) -> io::Result<bool>;
    /// `chat.inject(html)`.
    fn inject(&self, html: String) -> String;
    /// `chat.section_files()`: files folded into `X-Page-Rev`.
    fn section_files(&self) -> Vec<PathBuf>;
}

/// The view-dispatch seam. Each method stands for one in-process call of
/// `dashboard-serve.py`; the `dashboard-serve.py` line it replaces is named.
pub trait Views: Send + Sync {
    /// `dashboard_il.aggregate(...)` (`GET /api/il`).
    ///
    /// # Errors
    /// The view failed.
    fn il(&self) -> Result<String, ViewError>;
    /// `dashboard_archctx.architect_ctx(projects_dir, root)`: the
    /// Architect's context band dict, inside the harness build.
    ///
    /// # Errors
    /// The view failed; the build fails with it.
    fn architect_ctx(&self, projects_dir: &Path, root: Option<&str>) -> Result<String, ViewError>;
    /// `dashboard_pane.capture(session, lines)`.
    ///
    /// # Errors
    /// The capture raised.
    fn pane(&self, session: &str, lines: Option<&str>) -> Result<PaneOutcome, ViewError>;
    /// `dashboard_il.session_views(dashboard_il.aggregate(...), sessions)`
    /// for `GET /api/fleet`; `sessions` is the dumped fleet status map. A
    /// failure leaves `il` as `{}`.
    ///
    /// # Errors
    /// The view failed.
    fn fleet_il(&self, sessions: &str) -> Result<String, ViewError>;
    /// `projects_view.get(sess_ids)`; `session_ids` is the dumped `{name: doc id}`.
    ///
    /// # Errors
    /// The view failed.
    fn projects(&self, session_ids: &str) -> Result<String, ViewError>;
    /// `key_names.get(refresh)`.
    ///
    /// # Errors
    /// The view failed.
    fn key_names(&self, refresh: bool) -> Result<String, ViewError>;
    /// `cli_profiles.snapshot(...)`: `Ok(Err(msg))` is a `ProfileError` (500
    /// `cli_profiles_unreadable`).
    ///
    /// # Errors
    /// Any other failure.
    fn cli_profiles(&self, refresh: bool) -> Result<Result<String, String>, ViewError>;
    /// `dashboard_build.build(now, days, ...)` with `build_context.read` (W3d2).
    ///
    /// # Errors
    /// The view failed.
    fn build(&self, days: i64) -> Result<String, ViewError>;
    /// The cancel route's lookup: the Build view's items as a JSON list.
    ///
    /// # Errors
    /// The lookup failed; the cancel answers 500.
    fn build_items(&self) -> Result<String, ViewError>;
    /// `gh run cancel` (`dashboard_cancel.gh_cancel`): `(ok, detail)`.
    fn cancel_run(&self, repo: &str, run_id: &str) -> (bool, String);
    /// `dashboard_secrets.refusal(method, verb, headers, ...)`, the write
    /// guard with the per-launch CSRF token: `None` admits the request.
    fn write_refusal(
        &self,
        method: &str,
        verb: &str,
        header: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(u16, String, String)>;
    /// `dashboard_tasks.stream(..., since, now)`.
    ///
    /// # Errors
    /// The view failed.
    fn tasks_stream(&self, since: Option<f64>) -> Result<String, ViewError>;
    /// `dashboard_tasks.build(..., days)`.
    ///
    /// # Errors
    /// The view failed.
    fn tasks(&self, days: i64) -> Result<String, ViewError>;
    /// `dashboard_viz.cached(server.viz_cache, ..., days)`: the server owns
    /// the cache and passes it in.
    ///
    /// # Errors
    /// The view failed.
    fn viz(&self, cache: &DiskSwr, days: i64) -> Result<String, ViewError>;
    /// `annotate_movement(dashboard_viz.with_projects(docs))`: the items list
    /// (dumped `[{id, version, data}]`) with computed `data.project` and
    /// `data.movement` (W3d2 task_movement, W4b viz).
    ///
    /// # Errors
    /// The view failed.
    fn annotate_items(&self, docs: String) -> Result<String, ViewError>;
    /// Why: the view memo must see a change to what [`Self::annotate_items`]
    /// reads outside the store, on the next request (#13585).
    /// What: the files it reads besides the docs; `None` (the default) when
    /// unknown, which keeps every items body out of the view memo.
    /// Test: `a_project_mapping_change_is_seen_on_the_next_get`.
    fn annotate_inputs(&self) -> Option<Vec<PathBuf>> {
        None
    }
    /// `dashboard_media.media_rows(...)` for the sorted wanted types.
    ///
    /// # Errors
    /// The view failed.
    fn media_rows(&self, want: &[String]) -> Result<String, ViewError>;
    /// `_brief_rows`: `dashboard_media.brief_rows(...)` over `list_briefs(...)`
    /// (with `brief_views` parsing, archived and registry rows) and, in
    /// architect mode, `brief_views.mark_for_you` over the open items.
    ///
    /// # Errors
    /// The view failed.
    fn brief_rows(&self) -> Result<String, ViewError>;
    /// `dashboard_media.resolve_media(...)`: the file and its content type.
    fn resolve_media(&self, project: &str, segs: &[String]) -> Option<(PathBuf, String)>;
    /// `brief_views.project_roots(projects, project, rel)[1:]`: the roots
    /// after the live checkout where a moved brief keeps its old path (the
    /// archive root holds only `local/briefs/...`).
    fn archive_roots(&self, project: &str, rel: &[String]) -> Vec<PathBuf>;
    /// `dashboard_media.archive_media(store, ..., id)`.
    ///
    /// # Errors
    /// The view failed.
    fn archive_media(&self, id: &str) -> Result<String, ViewError>;
    /// `share_sync` for one resolved doc: `None` is `{"share": false}`.
    ///
    /// # Errors
    /// The view failed.
    fn doc_sync(&self, real: &Path, refresh: bool) -> Result<Option<String>, ViewError>;
    /// `dashboard_attach.serve_file(store, item, name)`.
    ///
    /// # Errors
    /// Unknown item or file.
    fn attachment(&self, item: &str, name: &str) -> Result<Attachment, ViewError>;
    /// `dashboard_attach.max_bytes()`.
    fn attach_max_bytes(&self) -> u64;
    /// `dashboard_attach.handle_upload(...)` over the read body.
    ///
    /// # Errors
    /// The upload was refused.
    fn attach_upload(
        &self,
        item: &str,
        name: &str,
        body: &[u8],
        actor: &str,
    ) -> Result<String, ViewError>;
    /// `dashboard_updates.check_item(root, id, inbox, 4.0)`: `{added, pending, errors}`.
    ///
    /// # Errors
    /// The ingest pass failed.
    fn check_updates(&self, item: &str) -> Result<String, ViewError>;
    /// A handler that writes its own response.
    ///
    /// # Errors
    /// The response write failed.
    fn handle(&self, route: OwnRoute, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()>;
    /// The `--chat` mount, when on.
    fn chat(&self) -> Option<&dyn ChatMount> {
        None
    }
    /// `dashboard_http.features()`: which optional backends this install
    /// serves, as `(name, on)` in answer order. Empty (the default) leaves
    /// `/config.json` without a `features` key, which the page reads as
    /// "everything on".
    // #12717: PR3a-1, the page hides a tab whose routes this build still 404s.
    fn features(&self) -> Vec<(&'static str, bool)> {
        Vec::new()
    }
}
