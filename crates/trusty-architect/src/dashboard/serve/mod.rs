//! The dashboard request handler: the port of `dashboard-serve.py` (#12302 W5b).
//!
//! Why: the Architect dashboard is served by a Python stdlib server; the port
//! moves its routing, guards, caches and framing into this crate while the
//! Python keeps serving until the cutover. The port opens no socket: ADR-0032
//! makes trusty-console the only TCP surface, so the console mounts it.
//! What: [`Dashboard::new`] builds the shared state from [`ServeOptions`];
//! [`Dashboard::handle`] answers one parsed request with its body and returns
//! the response the Python server would have written, HTTP/1.0 framing
//! included. The handler owns its shared state explicitly ([`State`]): the
//! store, the `X-Page-Rev` cache, the gzip memo, the media [`SwrCache`], the
//! viz [`DiskSwr`], the three [`HarnessCache`]s, the harness read state and
//! the doc edit lock. Every view call goes through the [`Views`] seam.
//! Module map: `http` (framing), `ctx` (`_send`/`_err`), `route` (the
//! dispatch table), `api` (the store API), `docs` (files, doc reader, media
//! files), `live` (the harness and fleet routes over `dashboard::harness`),
//! `page` (shim, rev, nav), `guard`, `gzip`, `url`, the caches and `events`;
//! `annotate` is the items list's reader cost (#12717), and `annotated` its
//! production [`Views`] with the store-backed readers.
//! The SSE stream `GET /api/events` answers with an open [`EventStream`]
//! the host sends on ([`DashResponse::take_events`], #13508).
//! Known gaps: the tailscale lookup, the discovery file and the command line
//! are not ported in this slice (the brief listing and the project allowlist
//! reader are in `live_views`, #12717).
//! Test: `tests/dashboard_serve_parity.rs` (goldens from the frozen Python),
//! `src/dashboard/serve/tests.rs`.

pub mod annotate; // #12717: the items annotate cost (step 2)
pub mod annotated; // #12717: the production `annotate_items` and readers (step 4)
mod api;
mod ctx;
// #12302: the cache's reader is the W4b viz view (#12299), behind the seam.
#[allow(dead_code)]
mod diskswr;
mod docs;
mod events;
#[cfg(test)]
mod events_tests; // #13508: the SSE broker and route
mod guard;
mod gzip;
mod harness_cache;
mod http;
mod items;
#[cfg(test)]
mod list_memo_tests; // #13585: the shared items list read
mod live;
pub mod live_views; // #12717: PR1, the production `Views` and `production()`
pub(crate) mod page;
mod prefix; // #12717: PR3a-1, the page under a mount prefix
mod reader;
mod route;
mod seam;
mod swr;
#[cfg(test)]
mod tests;
mod url;
mod view_memo; // #13585: the early ETag check and the view body memo
mod views;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[allow(unused_imports)] // #12302: used by the W4b viz view and the tests.
pub(crate) use diskswr::Compute;
pub use diskswr::DiskSwr;
pub use events::{
    Broker, Event, EventStream, HEARTBEAT, HEARTBEAT_FRAME, INTERVAL, StreamError, VersionSource,
};
pub use guard::{
    DEFAULT_PORT, LOCAL_NAMES, allowed_names, console_origin, origin_allowed, tailnet_origin,
};
pub use harness_cache::HarnessCache;
pub use http::{DashRequest, DashResponse};
pub use page::session_config;
pub use prefix::{Prefix, PrefixError};
pub use seam::{Attachment, ChatMount, Exchange, OwnRoute, PaneOutcome, ViewError, Views};
pub use swr::SwrCache;

use crate::clock::Clock;
use crate::dashboard::store::py::PyStore;
use crate::pyjson_load::PyValue;

/// `MAX_BODY`.
pub(crate) const MAX_BODY: usize = 1 << 20;

/// `{name: root}` of the doc reader's projects, read per request.
pub type ProjectsFn = Arc<dyn Fn() -> Vec<(String, PathBuf)> + Send + Sync>;

/// The live tmux session names, `None` when unknown.
pub type TmuxProbe = Arc<dyn Fn() -> Option<std::collections::BTreeSet<String>> + Send + Sync>;

/// Everything the server is given; no field has a live default.
#[derive(Clone)]
pub struct ServeOptions {
    /// The port of the page's own origin: a write's `Origin` and the
    /// key-names refresh are checked against it (the console's port when
    /// mounted). Nothing binds it.
    pub port: u16,
    /// Document store root (`--root`).
    pub store_root: PathBuf,
    /// Store format, `dir` or `jsonl`.
    pub store_format: String,
    /// `schemas/dashboard` of the checkout.
    pub schema_dir: PathBuf,
    /// `index.html`.
    pub page: PathBuf,
    /// `live.html`.
    pub live_page: PathBuf,
    /// `templates/dashboard` (`tokens.css`).
    pub static_dir: PathBuf,
    /// The vendor directory.
    pub vendor_dir: PathBuf,
    /// The instance vendor directory tried when a file is missing (`VENDOR_INSTANCE`).
    pub vendor_fallback: Option<PathBuf>,
    /// `local/briefs`.
    pub briefs: PathBuf,
    /// `local/usage/ledger.jsonl`.
    pub ledger: PathBuf,
    /// `local/il-dashboards.json`.
    pub nav_file: PathBuf,
    /// `inbox/`.
    pub inbox: PathBuf,
    /// The page config: `mode`, `title`, `briefs_base`, `storage_key`, ...
    pub config: Vec<(String, String)>,
    /// The doc reader's project allowlist.
    pub projects: ProjectsFn,
    /// Tailnet guard names.
    pub tailnet_names: Vec<String>,
    /// `/api/user`'s name when `meta/state` names none.
    pub owner_fallback: String,
    /// `viz_cache_dir`: viz and harness snapshots persist here (`None`: memory only).
    pub viz_cache_dir: Option<PathBuf>,
    /// The media cache TTL.
    pub media_ttl: Duration,
    /// The store's and the audit rows' clock.
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// `claude_projects`: the transcript tree the harness reads.
    pub claude_projects: PathBuf,
    /// `dashboard_harness.tmux_sessions()`: the live tmux sessions, `None`
    /// when tmux cannot be asked ([`crate::dashboard::harness::tmux_live`]).
    pub tmux: TmuxProbe,
    /// `dashboard_harness`'s `time.time()`: the Live snapshot's `now`.
    pub harness_clock: Arc<dyn Clock + Send + Sync>,
}

impl ServeOptions {
    /// A config value.
    pub(crate) fn config(&self, key: &str) -> Option<&str> {
        self.config
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// `config.get("mode") == "architect"`.
    pub(crate) fn architect(&self) -> bool {
        self.config("mode") == Some("architect")
    }
}

/// Why the handler could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The store could not be opened.
    #[error("store: {0}")]
    Store(String),
}

/// `server.harness_body` memo: the snapshot, its JSON and its gzip.
pub(crate) type HarnessBody = (Arc<PyValue>, Vec<u8>, Vec<u8>);

/// The server's shared state, explicit (no globals).
pub(crate) struct State {
    pub(crate) opts: ServeOptions,
    /// #12717: the mount the page is served under; `None` serves it as is.
    pub(crate) prefix: Option<Prefix>,
    pub(crate) views: Arc<dyn Views>,
    pub(crate) store: Arc<PyStore>,
    pub(crate) revs: page::RevCache,
    pub(crate) gzip: gzip::GzipMemo,
    pub(crate) media: SwrCache<(String, Vec<String>), (Vec<u8>, String)>,
    pub(crate) viz: DiskSwr,
    pub(crate) harness: HarnessCache,
    pub(crate) harness_fast: HarnessCache,
    pub(crate) fleet: HarnessCache,
    pub(crate) harness_state: Arc<crate::dashboard::harness::HarnessState>,
    pub(crate) hbody: Mutex<Option<HarnessBody>>,
    pub(crate) doc_put: Mutex<()>,
    /// #13585: `GET /api/<coll>` bodies per list generation.
    pub(crate) view_memo: view_memo::ViewMemo,
    /// #13508: the clients of `GET /api/events` and their store watcher.
    pub(crate) events: Broker,
}

impl State {
    /// `server.rev()`: the page plus `tokens.css` (when present) and the
    /// chat section files.
    pub(crate) fn rev(&self) -> Result<String, page::RevError> {
        let mut paths = vec![self.opts.page.clone()];
        let t = self.opts.static_dir.join("tokens.css");
        if t.is_file() {
            paths.push(t);
        }
        if let Some(chat) = self.views.chat() {
            paths.extend(chat.section_files());
        }
        self.revs.page_rev(&paths)
    }
}

/// The dashboard: shared state plus the one request entry point.
///
/// Why: trusty-console serves the dashboard's routes (ADR-0032); this crate
/// stays framework-free, so the console adapts its requests to [`DashRequest`].
/// What: [`Dashboard::handle`] runs `handle_one_request` from the method
/// check on: an unsupported method is `send_error(501)`, anything else goes
/// through the route table. It blocks on file and view I/O, so an async
/// caller runs it on a blocking thread. `Send + Sync`: one value serves
/// concurrent requests, as `ThreadingHTTPServer` does.
/// Test: `dashboard_serve_matches_python_goldens`,
/// `cancel_answers_500_when_the_lookup_or_audit_fails`.
pub struct Dashboard {
    state: State,
}

impl Dashboard {
    /// Opens the store and builds the caches for `opts`.
    ///
    /// # Errors
    /// The store cannot open.
    pub fn new(opts: ServeOptions, views: Arc<dyn Views>) -> Result<Self, ServeError> {
        Ok(Self {
            state: api::new_state(opts, views)?,
        })
    }

    /// Serves the page under `prefix` (the console mount): the page and the
    /// Live page are adapted as [`Prefix::adapt`] says. Not called, the
    /// served bytes are the Python server's.
    // #12717: PR3a-1.
    #[must_use]
    pub fn with_prefix(mut self, prefix: Prefix) -> Self {
        self.state.prefix = Some(prefix);
        self
    }

    /// Answers one request whose body is `body`.
    pub fn handle(&self, req: DashRequest, body: Vec<u8>) -> DashResponse {
        if !matches!(
            req.method.as_str(),
            "GET" | "HEAD" | "PUT" | "PATCH" | "POST" | "DELETE"
        ) {
            let msg = format!(
                "Unsupported method ({})",
                crate::pystr::py_repr(&req.method)
            );
            let mut out = Vec::new();
            // An in-memory write cannot fail.
            let _ = http::send_error(&mut out, 501, &msg, false);
            return DashResponse::parse(out);
        }
        route::dispatch(&self.state, http::Conn::new(req, body)).into_response()
    }

    /// Ends every open event stream and refuses new ones. The host calls it
    /// when it starts to shut down, so no stream holds the shutdown open.
    /// Does not block.
    /// Test: `close_ends_open_streams_and_refuses_new_ones`.
    // #13508
    pub fn close_events(&self) {
        self.state.events.close();
    }

    /// The event streams open now.
    pub fn event_clients(&self) -> usize {
        self.state.events.count()
    }

    /// The largest body any route reads: `MAX_BODY`, or the attachment cap
    /// when that is larger. A caller may refuse a longer body unread.
    pub fn max_body(&self) -> u64 {
        (MAX_BODY as u64).max(self.state.views.attach_max_bytes())
    }
}
