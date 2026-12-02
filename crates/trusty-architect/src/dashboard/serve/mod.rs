//! The dashboard server: the port of `dashboard-serve.py` (#12302 W5b).
//!
//! Why: the Architect dashboard is served by a Python stdlib server; the port
//! moves its routing, guards, caches and framing into this crate while the
//! Python keeps serving until the cutover (soak and launchd are later slices).
//! What: [`DashServer::start`] binds a loopback address only (port 0 in
//! tests; never a non-loopback IP) and serves HTTP/1.0, one request per
//! connection and one thread per connection, as `ThreadingHTTPServer` does.
//! The server owns its shared state explicitly ([`State`]): the store, the
//! `X-Page-Rev` cache, the gzip memo, the media [`SwrCache`], the viz
//! [`DiskSwr`], the three [`HarnessCache`]s, the harness read state, the SSE
//! [`Broker`] and the doc edit lock. Every view call goes through the [`Views`] seam.
//! Module map: `http` (framing), `ctx` (`_send`/`_err`), `route` (the
//! dispatch table), `api` (the store API), `docs` (files, doc reader, media
//! files), `live` (the harness and fleet routes over `dashboard::harness`),
//! `page` (shim, rev, nav), `guard`, `gzip`, `url`, the caches and `events`.
//! Known gaps: the brief listing (`list_briefs`), the
//! project allowlist reader (`load_projects`), tailscale lookup, the
//! discovery file and the command line are not ported in this slice.
//! Test: `tests/dashboard_serve_parity.rs` (goldens from the frozen Python),
//! `src/dashboard/serve/tests.rs`.

mod api;
mod ctx;
// #12302: the cache's reader is the W4b viz view (#12299), behind the seam.
#[allow(dead_code)]
mod diskswr;
mod docs;
mod events;
mod guard;
mod gzip;
mod harness_cache;
mod http;
mod items;
mod live;
pub(crate) mod page;
mod reader;
mod route;
mod seam;
mod swr;
#[cfg(test)]
mod tests;
mod url;
mod views;

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[allow(unused_imports)] // #12302: used by the W4b viz view and the tests.
pub(crate) use diskswr::Compute;
pub use diskswr::DiskSwr;
pub use events::{Broker, Event, VersionSource};
pub use guard::{
    DEFAULT_PORT, LOCAL_NAMES, allowed_names, console_origin, host_allowed, origin_allowed,
    tailnet_origin,
};
pub use harness_cache::HarnessCache;
pub use page::session_config;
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
    /// Address to bind; must be a loopback IP (port 0 picks one).
    pub bind: SocketAddr,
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

/// Why the server could not start.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The bind address is not a loopback IP.
    #[error("refusing to bind {0}: the dashboard binds loopback only")]
    NotLoopback(SocketAddr),
    /// The bind failed.
    #[error("cannot bind {addr}: {source}")]
    Bind {
        /// The address.
        addr: SocketAddr,
        /// The error.
        source: std::io::Error,
    },
    /// The store could not be opened.
    #[error("store: {0}")]
    Store(String),
}

/// `server.harness_body` memo: the snapshot, its JSON and its gzip.
pub(crate) type HarnessBody = (Arc<PyValue>, Vec<u8>, Vec<u8>);

/// The server's shared state, explicit (no globals).
pub(crate) struct State {
    pub(crate) opts: ServeOptions,
    pub(crate) views: Arc<dyn Views>,
    pub(crate) store: Arc<PyStore>,
    pub(crate) port: u16,
    pub(crate) revs: page::RevCache,
    pub(crate) gzip: gzip::GzipMemo,
    pub(crate) media: SwrCache<(String, Vec<String>), (Vec<u8>, String)>,
    pub(crate) viz: DiskSwr,
    pub(crate) harness: HarnessCache,
    pub(crate) harness_fast: HarnessCache,
    pub(crate) fleet: HarnessCache,
    pub(crate) harness_state: Arc<crate::dashboard::harness::HarnessState>,
    pub(crate) hbody: Mutex<Option<HarnessBody>>,
    pub(crate) broker: Broker,
    pub(crate) doc_put: Mutex<()>,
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

/// A running server; [`DashServer::shutdown`] (or drop) stops accepting.
pub struct DashServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    state: Arc<State>,
}

impl DashServer {
    /// Binds `opts.bind` (loopback only) and serves on a background thread.
    ///
    /// # Errors
    /// A non-loopback address, a failed bind, or a store that cannot open.
    pub fn start(opts: ServeOptions, views: Arc<dyn Views>) -> Result<Self, ServeError> {
        if !opts.bind.ip().is_loopback() {
            return Err(ServeError::NotLoopback(opts.bind));
        }
        let listener = TcpListener::bind(opts.bind).map_err(|source| ServeError::Bind {
            addr: opts.bind,
            source,
        })?;
        let addr = listener.local_addr().map_err(|source| ServeError::Bind {
            addr: opts.bind,
            source,
        })?;
        let state = Arc::new(api::new_state(opts, views, addr.port())?);
        let stop = Arc::new(AtomicBool::new(false));
        let (st, flag) = (Arc::clone(&state), Arc::clone(&stop));
        std::thread::spawn(move || accept_loop(&listener, &st, &flag));
        Ok(Self { addr, stop, state })
    }

    /// The bound address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The SSE broker (tests read its client count).
    pub fn broker(&self) -> &Broker {
        &self.state.broker
    }

    /// Stops accepting connections; requests in flight finish.
    pub fn shutdown(&self) {
        if !self.stop.swap(true, Ordering::SeqCst) {
            // Wake the blocking accept.
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        }
    }
}

impl Drop for DashServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(listener: &TcpListener, st: &Arc<State>, stop: &AtomicBool) {
    for conn in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = conn else { continue };
        let st = Arc::clone(st);
        std::thread::spawn(move || serve_one(stream, &st));
    }
}

/// `handle_one_request` for one connection.
fn serve_one(stream: TcpStream, st: &State) {
    let Ok((mut reader, mut writer)) = http::Conn::accept(stream) else {
        return;
    };
    let req = match http::read_request(&mut reader) {
        Ok(Some(Ok(req))) => req,
        Ok(Some(Err((code, msg)))) => {
            let _ = http::send_error(&mut writer, code, &msg, false);
            return;
        }
        Ok(None) | Err(_) => return,
    };
    if !matches!(
        req.method.as_str(),
        "GET" | "HEAD" | "PUT" | "PATCH" | "POST" | "DELETE"
    ) {
        let msg = format!(
            "Unsupported method ({})",
            crate::pystr::py_repr(&req.method)
        );
        let _ = http::send_error(&mut writer, 501, &msg, false);
        return;
    }
    let conn = http::Conn::new(req, reader, writer);
    route::dispatch(st, conn);
}
