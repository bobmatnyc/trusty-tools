//! `ServiceConnector` for Trusty Assistants (#13252).
//!
//! Why: the console serves the assistants page at `/tools/assistants/`, but
//! the home Services list had no row for it, so the page could only be reached
//! by typing its URL. A roster entry gives it the same front door as every
//! other service.
//!
//! What: [`AssistantsConnector::detect`] reads three facts and maps them with
//! [`status_for`]: whether `ta` is on PATH, whether any instance home exists
//! (`assistants_uds::list_instances` over `assistants_uds::assistants_root`),
//! and whether one instance's ask-daemon socket (`assistants_uds::socket_path_in`)
//! accepts a connect. There is no single resident process, so the lifecycle is
//! `OnDemand` and the CPU and memory columns stay empty (no pid source).
//!
//! Probe bound: at most [`MAX_PROBED_SOCKETS`] (8) connects per poll, each
//! limited to [`PROBE_TIMEOUT`] (250 ms), stopping at the first serving socket.
//! Only instances whose socket file exists are dialled. A roster poll
//! therefore spends at most 2 s here, however many dead sockets lie around.
//!
//! Test: the `tests` module below, and `tests/services_assistants.rs` for the
//! HTTP route.

use std::path::{Path, PathBuf};
use std::time::Duration;

use trusty_common::uds::probe::{SocketVerdict, probe_socket_verdict};

use crate::assistants_uds::{AGENTS_APP_NAME, assistants_root, list_instances, socket_path_in};
use crate::connector::{ServiceConnector, ServiceInfo, ServiceLifecycle, ServiceStatus};

use super::helpers::binary_on_path;

/// The binary that manages assistant instances.
const BINARY: &str = "ta";

/// How long one ask-socket connect may take. A local socket answers in
/// microseconds; a dead one refuses at once. Only a wedged listener waits.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// The most ask sockets one poll dials, so the poll is bounded at
/// `MAX_PROBED_SOCKETS * PROBE_TIMEOUT` (2 s).
pub(crate) const MAX_PROBED_SOCKETS: usize = 8;

/// The row's status from the three facts `detect` reads.
///
/// Why: a pure mapping, so the whole matrix is testable without `ta` on PATH.
/// What: a serving socket is `Running`; otherwise `ta` on PATH or an instance
/// home is `Available`; otherwise `Absent`.
/// Test: `status_matrix_matches_the_issue`.
pub(crate) fn status_for(ta_on_path: bool, has_instances: bool, serving: bool) -> ServiceStatus {
    if serving {
        ServiceStatus::Running
    } else if ta_on_path || has_instances {
        ServiceStatus::Available
    } else {
        ServiceStatus::Absent
    }
}

/// Whether any of `sockets` accepts a connect, under the probe bound.
///
/// Why a thread of its own: `detect()` is synchronous and runs inside
/// `spawn_blocking`; blocking on a runtime from a runtime worker panics, so the
/// probes run on a current-thread runtime on a fresh thread (as `events` does).
/// What: skips paths that are not socket files, dials at most
/// [`MAX_PROBED_SOCKETS`] of the rest with [`PROBE_TIMEOUT`] each, and returns
/// at the first `Serving`. Any runtime or thread failure reads as not serving.
/// Test: `a_serving_socket_reads_running`, `probes_stop_at_the_cap`.
pub(crate) fn any_serving(sockets: Vec<PathBuf>) -> bool {
    use std::os::unix::fs::FileTypeExt as _;

    let candidates: Vec<PathBuf> = sockets
        .into_iter()
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_socket()))
        .take(MAX_PROBED_SOCKETS)
        .collect();
    if candidates.is_empty() {
        return false;
    }
    let dial = std::thread::Builder::new()
        .name("console-assistants-probe".to_owned())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            Some(rt.block_on(async {
                for path in &candidates {
                    if probe_socket_verdict(path, PROBE_TIMEOUT).await == SocketVerdict::Serving {
                        return true;
                    }
                }
                false
            }))
        });
    dial.ok()
        .and_then(|h| h.join().ok())
        .flatten()
        .unwrap_or(false)
}

/// ServiceConnector for Trusty Assistants.
///
/// What: implements `detect()` per the module docs.
/// Test: see the module docs.
pub struct AssistantsConnector {
    /// Override for the assistants root (tests), so a test never reads the
    /// operator's instance homes.
    root: Option<PathBuf>,
    /// Override for the data directory holding the ask sockets (tests).
    data_dir: Option<PathBuf>,
}

impl AssistantsConnector {
    /// Create a connector over the paths `ta` itself resolves.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: None,
            data_dir: None,
        }
    }

    /// Create a connector over `root` (instance homes) and `data_dir` (sockets).
    ///
    /// Test: `a_serving_socket_reads_running`.
    #[must_use]
    pub fn with_dirs(root: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            root: Some(root),
            data_dir: Some(data_dir),
        }
    }

    /// The instance homes, or why they could not be listed.
    fn instances(&self) -> Result<Vec<crate::assistants_uds::InstanceId>, String> {
        let root = match &self.root {
            Some(r) => r.clone(),
            None => assistants_root()?,
        };
        list_instances(&root)
            .map_err(|e| format!("cannot list assistant instances in {}: {e}", root.display()))
    }

    /// The ask-socket data directory, or why it could not be resolved.
    fn data_dir(&self) -> Result<PathBuf, String> {
        match &self.data_dir {
            Some(d) => Ok(d.clone()),
            None => trusty_common::resolve_data_dir_no_create(AGENTS_APP_NAME)
                .map_err(|e| format!("cannot resolve the assistants data directory: {e:#}")),
        }
    }

    /// Whether one instance's ask daemon is serving, and any reason it could
    /// not be checked.
    fn serving(&self, ids: &[crate::assistants_uds::InstanceId]) -> (bool, Option<String>) {
        if ids.is_empty() {
            return (false, None);
        }
        match self.data_dir() {
            Ok(dir) => (any_serving(sockets_in(&dir, ids)), None),
            Err(reason) => (false, Some(reason)),
        }
    }
}

/// The ask-socket path of each instance, in instance order.
fn sockets_in(dir: &Path, ids: &[crate::assistants_uds::InstanceId]) -> Vec<PathBuf> {
    ids.iter().map(|id| socket_path_in(dir, id)).collect()
}

impl Default for AssistantsConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceConnector for AssistantsConnector {
    fn id(&self) -> &'static str {
        "trusty-assistants"
    }

    fn display_name(&self) -> &'static str {
        "Trusty Assistants"
    }

    fn lifecycle(&self) -> ServiceLifecycle {
        ServiceLifecycle::OnDemand
    }

    /// Detect Trusty Assistants status.
    ///
    /// What: lists instances, probes their sockets under the bound, and maps
    /// the result with [`status_for`]. A listing or path failure becomes the
    /// row's hint, never a `Running`.
    /// Test: `a_serving_socket_reads_running`, `an_instance_without_a_daemon_is_available`.
    fn detect(&self) -> ServiceInfo {
        let (ids, list_err) = match self.instances() {
            Ok(ids) => (ids, None),
            Err(reason) => (Vec::new(), Some(reason)),
        };
        let (serving, dir_err) = self.serving(&ids);
        let status = status_for(binary_on_path(BINARY), !ids.is_empty(), serving);
        ServiceInfo {
            id: self.id().to_string(),
            display_name: self.display_name().to_string(),
            status,
            version: None,
            url: None,
            hint: list_err.or(dir_err),
            lifecycle: self.lifecycle(),
            // No pid source: each instance runs its own on-demand daemon.
            cpu_pct: None,
            rss_bytes: None,
        }
    }
}

// ─── tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistants_uds::INSTRUCTIONS_FILE;

    /// Make an instance home named `id` under `root`.
    fn seed_instance(root: &Path, id: &str) {
        let home = root.join(id);
        std::fs::create_dir_all(&home).expect("mkdir");
        std::fs::write(home.join(INSTRUCTIONS_FILE), b"x").expect("write");
    }

    /// Leave a socket file at `path` that refuses connects (bound, never
    /// listened; see `events::tests::a_stale_socket_is_observed_stale`).
    fn stale_socket(path: &Path) {
        let socket = tokio::net::UnixSocket::new_stream().expect("socket");
        socket.bind(path).expect("bind");
        drop(socket);
    }

    /// Why (#13252): the issue's three statuses, and no other combination.
    /// Test: this is the test.
    #[test]
    fn status_matrix_matches_the_issue() {
        assert_eq!(status_for(false, false, false), ServiceStatus::Absent);
        assert_eq!(status_for(true, false, false), ServiceStatus::Available);
        assert_eq!(status_for(false, true, false), ServiceStatus::Available);
        assert_eq!(status_for(true, true, false), ServiceStatus::Available);
        assert_eq!(status_for(false, true, true), ServiceStatus::Running);
        assert_eq!(status_for(true, true, true), ServiceStatus::Running);
    }

    /// Why (#13252): one serving ask daemon makes the row `Running`, whether
    /// or not `ta` is on this machine's PATH.
    /// What: seeds two instances, binds a listener at the second's socket.
    /// Test: this is the test.
    #[test]
    fn a_serving_socket_reads_running() {
        let root = tempfile::tempdir().expect("root");
        let data = tempfile::tempdir().expect("data");
        seed_instance(root.path(), "alpha");
        seed_instance(root.path(), "beta");
        let id = crate::assistants_uds::InstanceId::parse("beta").expect("id");
        let _listener =
            std::os::unix::net::UnixListener::bind(socket_path_in(data.path(), &id)).expect("bind");
        let info =
            AssistantsConnector::with_dirs(root.path().to_owned(), data.path().to_owned()).detect();
        assert_eq!(info.status, ServiceStatus::Running);
        assert_eq!(info.id, "trusty-assistants");
        assert_eq!(info.display_name, "Trusty Assistants");
        assert_eq!(info.lifecycle, ServiceLifecycle::OnDemand);
        assert!(info.cpu_pct.is_none() && info.rss_bytes.is_none());
    }

    /// Why (#13252): an instance home with no daemon is ready, not running.
    /// What: one instance, a stale socket file; then an empty root.
    /// Test: this is the test.
    #[test]
    fn an_instance_without_a_daemon_is_available() {
        let root = tempfile::tempdir().expect("root");
        let data = tempfile::tempdir().expect("data");
        seed_instance(root.path(), "alpha");
        let id = crate::assistants_uds::InstanceId::parse("alpha").expect("id");
        stale_socket(&socket_path_in(data.path(), &id));
        let c = AssistantsConnector::with_dirs(root.path().to_owned(), data.path().to_owned());
        assert_eq!(c.detect().status, ServiceStatus::Available);

        let empty = tempfile::tempdir().expect("empty");
        let info = AssistantsConnector::with_dirs(empty.path().to_owned(), data.path().to_owned())
            .detect();
        let expected = if which::which(BINARY).is_ok() {
            ServiceStatus::Available
        } else {
            ServiceStatus::Absent
        };
        assert_eq!(info.status, expected);
    }

    /// Why (#13252): the poll must stay bounded with many dead sockets, so
    /// only the first `MAX_PROBED_SOCKETS` socket files are dialled.
    /// What: `MAX_PROBED_SOCKETS` stale sockets ahead of one serving socket
    /// read as not serving; with one stale socket fewer, the serving one is
    /// reached.
    /// Test: this is the test.
    #[test]
    fn probes_stop_at_the_cap() {
        let dir = tempfile::tempdir().expect("dir");
        let mut paths: Vec<PathBuf> = (0..MAX_PROBED_SOCKETS)
            .map(|i| dir.path().join(format!("s{i}.sock")))
            .collect();
        for p in &paths {
            stale_socket(p);
        }
        let live = dir.path().join("live.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&live).expect("bind");
        paths.push(live);
        assert!(
            !any_serving(paths.clone()),
            "the socket past the cap is never dialled"
        );
        paths.remove(0);
        assert!(
            any_serving(paths),
            "within the cap the serving socket is found"
        );
        assert!(!any_serving(vec![dir.path().join("missing.sock")]));
    }
}
