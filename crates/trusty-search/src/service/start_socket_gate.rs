//! One daemon per production data dir, on the production socket (#12840).
//!
//! Why: the daemon lock lives under the data dir (`daemon.lock`), not beside
//! the socket, because two daemons serving one data dir corrupt its indexes
//! (`daemon_lock.rs`). A `start` that moved only its socket — `--socket`, or
//! `TRUSTY_DATA_DIR_OVERRIDE` without `TRUSTY_DATA_DIR` — still took the
//! production lock. At boot a console-started daemon held it on a private
//! socket, the launchd `com.trusty.search` copy probed its own socket, saw no
//! healthy holder and exited 1.
//! What: [`check_start_socket`] refuses, before any lock or socket is touched,
//! a start whose data dir is the production one and whose socket is not
//! `<that data dir>/trusty-search.sock`. The production daemon therefore wins
//! in either boot order. An isolated data dir (`TRUSTY_DATA_DIR` /
//! `--data-dir` naming anything else) may bind any socket. A running daemon
//! records the socket it serves in `<data dir>/daemon.socket`
//! ([`write_socket_record`]) so the refusal can name the holder's socket.
//! Test: `tests/production_socket_gate_12840.rs` (two real daemons, both
//! orders) and `start_socket_gate_tests.rs` (the decision, the record).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// File name of the socket a daemon binds under its data dir.
pub const SOCKET_FILE_NAME: &str = "trusty-search.sock";

/// File under the data dir that names the socket the lock holder serves.
pub const SOCKET_RECORD_FILE: &str = "daemon.socket";

/// Test-only seam: a directory to treat as the production data dir.
///
/// Why: the real production data dir cannot be redirected for a spawned child
/// on macOS, and a test must never touch it. Production never sets this; a
/// set value is announced on stderr.
pub const TEST_PRODUCTION_DATA_DIR_ENV: &str = "TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR";

/// The socket the lock holder recorded, as far as it can be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HolderSocket {
    /// The record names the holder's pid; this is the socket it bound.
    Recorded(PathBuf),
    /// No record, an unreadable one, or one written by another pid.
    Unknown,
}

/// The live process holding the data dir's lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHolderInfo {
    pub pid: u32,
    pub socket: HolderSocket,
}

/// A start refused because it would serve the production data dir on another
/// socket.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", render_refusal(self))]
pub struct StartSocketRefused {
    /// The production data dir this start would have locked.
    pub data_dir: PathBuf,
    /// The socket this start would have bound.
    pub bind_socket: PathBuf,
    /// The socket the production daemon binds.
    pub production_socket: PathBuf,
    /// The current lock holder, when one is live.
    pub holder: Option<LockHolderInfo>,
}

/// Render the refusal text.
///
/// Why: the operator (or the auto-start caller) must learn who holds the data
/// dir and where to reach it, not only that the start failed.
/// What: names the data dir, both sockets, and the holder's pid and socket,
/// or says the socket is unknown, or that no daemon holds the lock.
/// Test: `the_refusal_names_the_holder_pid_and_socket`,
/// `an_older_holder_without_a_record_is_named_with_an_unknown_socket`.
fn render_refusal(r: &StartSocketRefused) -> String {
    let holder = match &r.holder {
        Some(LockHolderInfo {
            pid,
            socket: HolderSocket::Recorded(socket),
        }) => format!(
            "pid {pid} holds that data dir's lock and serves socket {}",
            socket.display()
        ),
        Some(LockHolderInfo {
            pid,
            socket: HolderSocket::Unknown,
        }) => format!(
            "pid {pid} holds that data dir's lock; its socket is unknown (it recorded \
             none, so it may be an older binary)"
        ),
        None => "no daemon holds that data dir's lock now".to_string(),
    };
    format!(
        "refusing to start (#12840): this daemon would serve the production data dir {} \
         on socket {}, but the production socket is {}. One data dir is served by one \
         daemon. {holder}. Reach the production daemon at {}, or isolate this daemon \
         with --data-dir / TRUSTY_DATA_DIR.",
        r.data_dir.display(),
        r.bind_socket.display(),
        r.production_socket.display(),
        r.production_socket.display(),
    )
}

/// A start the gate stops before it takes the production data dir's lock.
#[derive(Debug, thiserror::Error)]
pub enum StartSocketError {
    /// The start would serve the production data dir on another socket.
    #[error(transparent)]
    Refused(#[from] StartSocketRefused),
    /// #12840: the bind socket cannot be resolved. The daemon would take the
    /// production lock and only then fail on the same resolution.
    #[error(
        "refusing to start (#12840): cannot resolve the socket this daemon would bind for \
         the production data dir {}: {reason}. It would hold that data dir's lock and then \
         fail. Fix the environment, or isolate this daemon with --data-dir / TRUSTY_DATA_DIR.",
        data_dir.display()
    )]
    Unresolvable {
        /// The production data dir this start would have locked.
        data_dir: PathBuf,
        /// Why the bind socket could not be resolved.
        reason: String,
    },
}

/// The socket a `start` with no `--socket` binds, created nothing.
///
/// Why: the gate must know the socket before anything is created or bound.
/// What: `<override>/trusty-search.sock` for a non-empty override, otherwise
/// the shared derivation (which honours `TRUSTY_DATA_DIR_OVERRIDE`) — the rule
/// `socket::resolve_socket_path` applies, without its `create_dir_all`.
/// Test: `the_default_bind_socket_matches_the_daemons_rule`.
pub fn bind_socket_under(data_dir_override: Option<&OsStr>) -> anyhow::Result<PathBuf> {
    match data_dir_override.filter(|d| !d.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir).join(SOCKET_FILE_NAME)),
        None => trusty_common::daemon_socket_path_no_create("trusty-search"),
    }
}

/// Whether `lock_dir` is the production data dir.
///
/// What: true when it names a platform production location, or the directory
/// the [`TEST_PRODUCTION_DATA_DIR_ENV`] seam supplies.
/// Test: `a_seamed_dir_is_production_and_a_tempdir_is_not`.
pub fn is_production_dir(lock_dir: &Path, seam: Option<&OsStr>) -> bool {
    if let Some(dir) = seam.filter(|d| !d.is_empty()) {
        if normalize(Path::new(dir)) == normalize(lock_dir) {
            return true;
        }
    }
    super::data_dir::names_production_data_dir(lock_dir)
}

/// The production socket a start violates, or `None` when it may proceed.
///
/// Why: the pure core of the gate, testable without a process.
/// What: `None` for a non-production data dir (isolated: any socket) or for a
/// socket that is `<lock_dir>/trusty-search.sock` once both are normalized
/// (parent canonicalized, relative made absolute). Otherwise
/// `Some(<lock_dir>/trusty-search.sock)`.
/// Test: `only_a_production_dir_on_another_socket_is_refused`,
/// `a_console_shaped_socket_is_a_production_mismatch`.
pub fn production_socket_mismatch(
    lock_dir: &Path,
    is_production: bool,
    bind_socket: &Path,
) -> Option<PathBuf> {
    if !is_production {
        return None;
    }
    let production = lock_dir.join(SOCKET_FILE_NAME);
    (normalize_socket(bind_socket) != normalize_socket(&production)).then_some(production)
}

/// Refuse a start that would serve the production data dir on another socket.
///
/// Why: see the module doc. Called by `start` before it touches the lock or
/// the socket directory, and by the auto-start guard before it spawns.
/// What: resolves the lock dir from `TRUSTY_DATA_DIR` exactly as the lock path
/// does and the bind socket from `named_socket` (`--socket`) or
/// [`bind_socket_under`]. Only on a refusal does it read the holder: the pid
/// from `daemon.lock` (live and flock-held) and its socket record. An
/// unresolvable lock dir is let through; the start then fails where it did
/// before. An unresolvable bind socket on the production data dir is refused
/// ([`StartSocketError::Unresolvable`]); on an isolated one it is let through.
/// Test: `tests/production_socket_gate_12840.rs`,
/// `an_unresolvable_bind_socket_is_refused_before_the_production_lock`.
pub fn check_start_socket(named_socket: Option<&Path>) -> Result<(), StartSocketError> {
    let data_dir_override = std::env::var_os("TRUSTY_DATA_DIR");
    let Some(lock_dir) = super::daemon::resolve_daemon_dir(data_dir_override.as_deref()) else {
        return Ok(());
    };
    let seam = std::env::var_os(TEST_PRODUCTION_DATA_DIR_ENV);
    if let Some(value) = seam.as_deref() {
        eprintln!(
            "{TEST_PRODUCTION_DATA_DIR_ENV}={} is set: a test-only seam. Unset it outside tests.",
            value.to_string_lossy()
        );
    }
    let production = is_production_dir(&lock_dir, seam.as_deref());
    let bind_socket = match named_socket {
        Some(path) => path.to_path_buf(),
        None => match bind_socket_under(data_dir_override.as_deref()) {
            Ok(path) => path,
            // #12840: the daemon resolves the same rule after it takes the
            // lock, so a production start fails closed here, before the lock.
            Err(e) if production => {
                return Err(StartSocketError::Unresolvable {
                    data_dir: lock_dir,
                    reason: format!("{e:#}"),
                });
            }
            Err(e) => {
                tracing::warn!("socket gate: cannot resolve the bind socket ({e:#}); skipping");
                return Ok(());
            }
        },
    };
    let Some(production_socket) = production_socket_mismatch(&lock_dir, production, &bind_socket)
    else {
        return Ok(());
    };
    let holder = super::daemon::running_daemon_pid().map(|pid| LockHolderInfo {
        pid,
        socket: read_holder_socket(&lock_dir, pid),
    });
    Err(StartSocketRefused {
        data_dir: lock_dir,
        bind_socket,
        production_socket,
        holder,
    }
    .into())
}

/// Record that `pid` serves `socket`, in `<data_dir>/daemon.socket`.
///
/// Why: the lock file holds the pid only, and its readers parse it whole, so
/// the socket goes in a sibling file. Written by the lock holder only.
/// What: `<pid>\n<socket>\n`, written to a temp file and renamed over the
/// record, so a reader never sees half a record.
/// Test: `a_written_record_reads_back_for_its_pid_only`.
pub fn write_socket_record(data_dir: &Path, pid: u32, socket: &Path) -> std::io::Result<()> {
    let tmp = data_dir.join(format!("{SOCKET_RECORD_FILE}.tmp.{pid}"));
    std::fs::write(&tmp, format!("{pid}\n{}\n", socket.to_string_lossy()))?;
    std::fs::rename(&tmp, data_dir.join(SOCKET_RECORD_FILE))
}

/// Parse a socket record for the holder `holder_pid`.
///
/// Why: a crashed holder leaves its record behind; a record is believed only
/// when it names the pid that holds the lock now.
/// What: `Recorded` when line 1 is `holder_pid` and line 2 is a non-empty
/// path; `Unknown` for anything else.
/// Test: `a_stale_record_from_another_pid_is_unknown`,
/// `a_malformed_record_is_unknown`.
pub fn parse_socket_record(raw: &str, holder_pid: u32) -> HolderSocket {
    let mut lines = raw.lines();
    let pid = lines.next().and_then(|l| l.trim().parse::<u32>().ok());
    let socket = lines.next().map(str::trim).filter(|s| !s.is_empty());
    match (pid, socket) {
        (Some(pid), Some(socket)) if pid == holder_pid => HolderSocket::Recorded(socket.into()),
        _ => HolderSocket::Unknown,
    }
}

/// Read the socket the holder `pid` recorded under `data_dir`.
///
/// What: [`parse_socket_record`] over the file; a missing or unreadable file
/// (an older holder) is `Unknown`.
/// Test: `an_older_holder_without_a_record_is_named_with_an_unknown_socket`.
pub fn read_holder_socket(data_dir: &Path, pid: u32) -> HolderSocket {
    match std::fs::read_to_string(data_dir.join(SOCKET_RECORD_FILE)) {
        Ok(raw) => parse_socket_record(&raw, pid),
        Err(_) => HolderSocket::Unknown,
    }
}

/// The canonical form of `p` when it exists, else `p` made absolute.
fn normalize(p: &Path) -> PathBuf {
    std::fs::canonicalize(p)
        .or_else(|_| std::path::absolute(p))
        .unwrap_or_else(|_| p.to_path_buf())
}

/// A socket path with its parent normalized; the socket itself may not exist.
fn normalize_socket(p: &Path) -> PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            normalize(parent).join(name)
        }
        _ => normalize(p),
    }
}

#[cfg(test)]
#[path = "start_socket_gate_tests.rs"]
mod tests;
