//! An assistant instance's stop state: a two-step, user-confirmed stop that
//! survives restarts (#12453, item 2; R11 Option A).
//!
//! Why: an instance keeps its identity and state until its user stops it, and
//! a stop must never happen by accident or come undone by a restart, an idle
//! exit or an upgrade. Every entry point (CLI ask, MCP `chat`, the daemon, the
//! console, `ta handoff`) asks this module before it acts.
//! What:
//! - `<home>/stopped.json` ([`STOPPED_FILE`], [`StoppedMarker`]): its
//!   existence means stopped. [`stop_state`] fails closed: an unparseable
//!   marker, or any stat error other than `NotFound`, reads as stopped.
//! - `<home>/stores/stop-request.json` ([`STOP_REQUEST_FILE`],
//!   [`StopRequest`]): [`request_stop`] writes a fresh nonce that expires
//!   [`STOP_NONCE_TTL_SECS`] later, replacing any earlier one;
//!   [`confirm_stop`] checks the nonce and expiry under the request's lock,
//!   writes the marker, then removes the request.
//! - `agenda` — goals and commitments (`<home>/stores/agenda.json`).
//!
//! Stop is terminal: there is no resume verb and nothing is deleted. The
//! operator's escape is removing `stopped.json` by hand. MCP and the console
//! have no stop verb. Time is a parameter, so tests inject the clock.
//! Test: `tests` — the whole module.

pub mod agenda;

#[cfg(test)]
mod tests;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::assistants::AssistantHome;
use crate::state_writer::{atomic_update, atomic_write};

/// The marker file whose existence means the instance is stopped.
pub const STOPPED_FILE: &str = "stopped.json";

/// The pending stop request, inside the home's `stores/` directory.
pub const STOP_REQUEST_FILE: &str = "stop-request.json";

/// How long a stop nonce stays valid, in seconds.
pub const STOP_NONCE_TTL_SECS: i64 = 120;

/// Format version of [`StoppedMarker`] and [`StopRequest`].
pub const LIFECYCLE_VERSION: u32 = 1;

/// The contents of `stopped.json`.
/// Test: `tests::a_confirmed_nonce_stops_the_instance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedMarker {
    pub v: u32,
    pub stopped_at: String,
    /// Which surface stopped it; only `cli` today.
    pub by: String,
    pub ta_version: String,
}

/// The contents of `stores/stop-request.json`.
/// Test: `tests::second_request_invalidates_first`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopRequest {
    pub v: u32,
    /// A uuid v4, printed for the user to type back.
    pub nonce: String,
    pub requested_at: String,
    pub expires_at: String,
}

/// Whether an instance may act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopState {
    Running,
    /// Stopped; `reason` is the sentence every refusal shows.
    Stopped {
        reason: String,
    },
}

impl StopState {
    /// The refusal reason when stopped.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Running => None,
            Self::Stopped { reason } => Some(reason),
        }
    }
}

/// What [`request_stop`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopRequestOutcome {
    /// A new request replaced any earlier one.
    Issued(StopRequest),
    /// The instance is already stopped; nothing was written.
    AlreadyStopped { reason: String },
}

/// What [`confirm_stop`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// The marker is written and the request removed.
    Stopped,
    /// The instance was already stopped; nothing was written.
    AlreadyStopped { reason: String },
}

/// A stop request or confirmation that changed nothing.
#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error("no stop is pending for `{id}`; run `ta stop {id}` first")]
    NoRequest { id: String },
    #[error(
        "the nonce does not match the latest stop request for `{id}` (a newer `ta stop` \
         replaces an older nonce); nothing was changed"
    )]
    WrongNonce { id: String },
    #[error(
        "the stop request for `{id}` expired at {expires_at}; run `ta stop {id}` again; \
         nothing was changed"
    )]
    Expired { id: String, expires_at: String },
    #[error("the stop request `{}` is unreadable: {reason}", path.display())]
    CorruptRequest { path: PathBuf, reason: String },
    #[error("{0}")]
    Io(String),
}

/// `<home>/stopped.json`.
pub fn marker_path(home: &AssistantHome) -> PathBuf {
    home.path().join(STOPPED_FILE)
}

/// `<home>/stores/stop-request.json`.
pub fn request_path(home: &AssistantHome) -> PathBuf {
    home.stores_dir().join(STOP_REQUEST_FILE)
}

/// Read `home`'s stop state, failing closed.
///
/// Why: a marker that cannot be read must never let a stopped instance run.
/// What: `NotFound` on the marker is [`StopState::Running`]; any other stat
/// error, a read error, or bytes that are not a [`StoppedMarker`] are
/// [`StopState::Stopped`] with a reason naming the marker. A leftover
/// `stopped.json.tmp` is not the marker.
/// Test: `tests::stale_tmp_without_marker_is_not_stopped`,
/// `tests::unparseable_marker_is_stopped`, `tests::an_unstatable_marker_is_stopped`.
pub fn stop_state(home: &AssistantHome) -> StopState {
    let path = marker_path(home);
    let escape = format!(
        "stop is terminal; to bring it back, remove {} by hand",
        path.display()
    );
    let stopped = |what: String| StopState::Stopped {
        reason: format!("{what}; {escape}"),
    };
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return StopState::Running,
        Err(e) => return stopped(format!("its stop marker cannot be checked ({e})")),
        Ok(_) => {}
    }
    let parsed = std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|raw| serde_json::from_slice::<StoppedMarker>(&raw).map_err(|e| e.to_string()));
    match parsed {
        Ok(m) => stopped(format!(
            "stopped at {} by {} (ta {})",
            m.stopped_at, m.by, m.ta_version
        )),
        Err(e) => stopped(format!(
            "its stop marker is unreadable ({e}), so it counts as stopped"
        )),
    }
}

/// Whether `home`'s stop marker was read and parsed as a recorded stop.
///
/// Why: #13116 — [`stop_state`] fails closed, so an unreadable or corrupt
/// marker also reads as stopped. The ask daemon exits 0 (launchd leaves it
/// down) only for a recorded stop; any other refusal must exit non-zero.
/// What: `true` only when the marker reads and parses as a [`StoppedMarker`].
/// A missing, unstat-able, unreadable or corrupt marker is `false`. No caller
/// other than the ask daemon's exit status uses it.
/// Test: `tests::a_recorded_stop_is_recorded_and_a_corrupt_marker_is_not`.
pub fn stop_is_recorded(home: &AssistantHome) -> bool {
    std::fs::read(marker_path(home))
        .ok()
        .is_some_and(|raw| serde_json::from_slice::<StoppedMarker>(&raw).is_ok())
}

/// The refusal sentence for a stopped `home`, or `None` when it may act.
/// Test: `tests::a_confirmed_nonce_stops_the_instance`.
pub fn refusal(home: &AssistantHome) -> Option<String> {
    stop_state(home)
        .reason()
        .map(|r| format!("assistant `{}` is stopped: {r}", home.id()))
}

/// Issue a stop nonce for `home`, valid until `now` + [`STOP_NONCE_TTL_SECS`].
///
/// What: a stopped instance is [`StopRequestOutcome::AlreadyStopped`] and
/// nothing is written. Otherwise the request file is replaced atomically, so
/// only the newest nonce can confirm.
/// Test: `tests::second_request_invalidates_first`,
/// `tests::a_request_on_a_stopped_instance_changes_nothing`.
pub fn request_stop(
    home: &AssistantHome,
    now: DateTime<Utc>,
) -> Result<StopRequestOutcome, LifecycleError> {
    if let StopState::Stopped { reason } = stop_state(home) {
        return Ok(StopRequestOutcome::AlreadyStopped { reason });
    }
    let request = StopRequest {
        v: LIFECYCLE_VERSION,
        nonce: uuid::Uuid::new_v4().to_string(),
        requested_at: now.to_rfc3339(),
        expires_at: (now + Duration::seconds(STOP_NONCE_TTL_SECS)).to_rfc3339(),
    };
    let body =
        serde_json::to_vec_pretty(&request).map_err(|e| LifecycleError::Io(e.to_string()))?;
    atomic_write(&request_path(home), &body).map_err(|e| LifecycleError::Io(format!("{e:#}")))?;
    Ok(StopRequestOutcome::Issued(request))
}

/// Stop `home` if `nonce` matches its unexpired stop request at `now`.
///
/// Why: the second step of a user-confirmed stop. A wrong, expired or
/// superseded nonce must change nothing on disk.
/// What: with no request file, fails before taking any lock (so not even a
/// lock file appears). Otherwise, under the request's lock: parse it, compare
/// the nonce, check `now <= expires_at`, write `stopped.json` atomically and
/// sync the home directory (a failed sync only warns), then remove the request.
/// Test: `tests::a_confirmed_nonce_stops_the_instance`,
/// `tests::a_failed_directory_sync_still_stops`,
/// `tests::wrong_nonce_changes_nothing`, `tests::expired_nonce_changes_nothing`,
/// `tests::second_request_invalidates_first`,
/// `tests::a_confirm_with_no_request_changes_nothing`.
pub fn confirm_stop(
    home: &AssistantHome,
    nonce: &str,
    now: DateTime<Utc>,
) -> Result<ConfirmOutcome, LifecycleError> {
    if let StopState::Stopped { reason } = stop_state(home) {
        return Ok(ConfirmOutcome::AlreadyStopped { reason });
    }
    let path = request_path(home);
    let id = home.id().to_string();
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(LifecycleError::NoRequest { id }),
        Err(e) => return Err(LifecycleError::Io(format!("{}: {e}", path.display()))),
        Ok(_) => {}
    }
    let mut verdict = Err(LifecycleError::NoRequest { id });
    atomic_update(&path, |existing| {
        verdict = check_and_stop(home, &path, existing, nonce, now);
        Ok(None)
    })
    .map_err(|e| LifecycleError::Io(format!("{e:#}")))?;
    verdict
}

/// The body of [`confirm_stop`], run with the request's lock held. A
/// concurrent confirm that won the lock first reads as already stopped.
fn check_and_stop(
    home: &AssistantHome,
    path: &Path,
    existing: Option<&[u8]>,
    nonce: &str,
    now: DateTime<Utc>,
) -> Result<ConfirmOutcome, LifecycleError> {
    if let StopState::Stopped { reason } = stop_state(home) {
        return Ok(ConfirmOutcome::AlreadyStopped { reason });
    }
    let id = home.id().to_string();
    let Some(raw) = existing else {
        return Err(LifecycleError::NoRequest { id });
    };
    let corrupt = |reason: String| LifecycleError::CorruptRequest {
        path: path.to_path_buf(),
        reason,
    };
    let request: StopRequest = serde_json::from_slice(raw).map_err(|e| corrupt(e.to_string()))?;
    if request.nonce != nonce.trim() {
        return Err(LifecycleError::WrongNonce { id });
    }
    let expires = DateTime::parse_from_rfc3339(&request.expires_at)
        .map_err(|e| corrupt(format!("expires_at: {e}")))?;
    if now > expires {
        return Err(LifecycleError::Expired {
            id,
            expires_at: request.expires_at,
        });
    }
    write_marker(home, now)?;
    // The marker is durable; a request left behind by a failed removal can
    // no longer confirm anything, because a stopped instance refuses first.
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(path = %path.display(), error = %e, "stop request not removed");
    }
    Ok(ConfirmOutcome::Stopped)
}

/// Write `stopped.json` atomically, then sync the home directory so the
/// rename survives a crash. A failed sync is a warning, not an error: the
/// marker is already in place, so the instance is stopped either way.
/// Test: `tests::a_failed_directory_sync_still_stops`.
fn write_marker(home: &AssistantHome, now: DateTime<Utc>) -> Result<(), LifecycleError> {
    let marker = StoppedMarker {
        v: LIFECYCLE_VERSION,
        stopped_at: now.to_rfc3339(),
        by: "cli".into(),
        ta_version: crate::build_info::VERSION.into(),
    };
    let body = serde_json::to_vec_pretty(&marker).map_err(|e| LifecycleError::Io(e.to_string()))?;
    atomic_write(&marker_path(home), &body).map_err(|e| LifecycleError::Io(format!("{e:#}")))?;
    // #12453: the rename is done; a sync error must not report a failed stop
    // (and skip the daemon signal) for an instance that is stopped.
    if let Err(e) = std::fs::File::open(home.path()).and_then(|dir| dir.sync_all()) {
        tracing::warn!(home = %home.path().display(), error = %e, "stop marker directory not synced");
    }
    Ok(())
}
