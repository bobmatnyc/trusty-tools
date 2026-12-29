//! Who may launch a fresh PM under a tmux name (#10101, slice G and D3c).
//!
//! Why: a fresh PM launch from the CLI (`tm launch`, `tm connect`, the
//! in-place `tm session start`) or the TUI `/connect` path must not start a
//! second session under a name another record already holds, must not run
//! unregistered when the daemon is gone, and must not leave a registration
//! behind when it fails (owner ruling, 2026-11-08 17:41Z; Architect ruling
//! 14:47Z). Every launch path reads its decision from this one module.
//! What: [`DaemonClient::claim_launch_name`] reads the managed list and the
//! legacy `Session` registry and answers a [`LaunchClaim`];
//! [`DaemonClient::require_reachable`] refuses an unreachable daemon before a
//! launch writes anything; [`Registered`] undoes a registration on failure.
//! Test: `launch_claim_tests.rs`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{DaemonCallError, DaemonClient, ManagedSessionSummary};
use crate::core::session::SessionId;
use crate::session_manager::ManagedSessionState;

/// What a launch under one tmux name may do (#10101 D3c).
#[derive(Debug, Clone)]
pub enum LaunchClaim {
    /// No record holds the name: launch a fresh PM under it.
    Free,
    /// A managed record in `Stopped` or `Errored` holds the name: resume that
    /// record through the daemon's resume route instead of launching.
    Resume(Box<ManagedSessionSummary>),
    /// A live legacy record for this same directory holds the name and its
    /// tmux session runs on its server: hand that session over, register
    /// nothing, type nothing.
    Running {
        /// The tmux session name.
        name: String,
        /// The socket of the server it runs on; `None` is the default server.
        socket: Option<PathBuf>,
    },
}

/// One row of `GET /sessions` (the legacy `Session` registry), as far as the
/// name rule reads it.
#[derive(Debug, Clone, Deserialize)]
pub struct LegacyRow {
    /// The record id.
    #[serde(default)]
    pub id: String,
    /// The directory the session was registered for.
    #[serde(default)]
    pub workdir: String,
    /// The tmux session name.
    #[serde(default)]
    pub tmux_name: String,
    /// The status word (`Active`, `Stopped`, ...); kept raw, so a word this
    /// build does not know still holds the name.
    #[serde(default)]
    pub status: Option<String>,
    /// The workspace server's socket; `None` is the default server.
    #[serde(default)]
    pub tmux_socket: Option<PathBuf>,
}

/// The non-terminal managed record that holds tmux name `name`, if any.
///
/// What: the rename rule (`rename.rs`, a name any other non-terminal record
/// holds is refused) over the daemon's wire summaries. The raw persisted
/// state decides (#3531); a state word this build does not know is treated
/// as live, so an unknown never frees the name.
/// Test: `a_live_managed_record_holds_its_name`.
pub fn name_holder<'a>(
    sessions: &'a [ManagedSessionSummary],
    name: &str,
) -> Option<&'a ManagedSessionSummary> {
    sessions.iter().find(|s| {
        s.name == name
            && !ManagedSessionState::from_wire(raw_state(s)).is_some_and(|st| st.is_terminal())
    })
}

/// The legacy record that holds tmux name `name`: any record of that name
/// whose status is not `Stopped` (#10101 D3c). An unknown or missing status
/// holds the name (fail closed).
/// Test: `a_live_legacy_record_holds_its_name_10101`.
pub fn legacy_name_holder<'a>(rows: &'a [LegacyRow], name: &str) -> Option<&'a LegacyRow> {
    rows.iter()
        .find(|r| r.tmux_name == name && r.status.as_deref() != Some("Stopped"))
}

/// The persisted state word a record is judged by (#3531).
fn raw_state(s: &ManagedSessionSummary) -> &str {
    s.persisted_state.as_deref().unwrap_or(&s.state)
}

/// Whether a managed holder in this state is resumed rather than refused:
/// `Stopped` or `Errored`, the two states the daemon's resume accepts.
fn resumable(s: &ManagedSessionSummary) -> bool {
    matches!(
        ManagedSessionState::from_wire(raw_state(s)),
        Some(ManagedSessionState::Stopped | ManagedSessionState::Errored)
    )
}

/// Whether the daemon is asked to settle this holder before the claim is
/// judged (#13708): `Active`, or `Stopped`, whose dead session may still have
/// a legacy row under the name. `Provisioning` is starting, never dead.
fn settleable(s: &ManagedSessionSummary) -> bool {
    matches!(
        ManagedSessionState::from_wire(raw_state(s)),
        Some(ManagedSessionState::Active | ManagedSessionState::Stopped)
    )
}

/// The normalized `owner/repo` of a remote URL or an `owner/repo` string,
/// through the shared parser (`trusty_common::github_path`); `None` when no
/// owner can be read, so an unknown identity never matches.
fn identity_of(raw: &str) -> Option<String> {
    let path = trusty_common::github_path::parse_github_path(raw)?;
    (path.owner != trusty_common::github_path::UNKNOWN_OWNER)
        .then(|| format!("{}/{}", path.owner, path.repo))
}

/// Whether `raw` names a remote (`scheme://` or scp-style `git@`), never a
/// local path whose last two segments would read as an owner/repo.
fn is_remote(raw: &str) -> bool {
    raw.contains("://") || raw.starts_with("git@")
}

/// The project a managed record belongs to: its `source_id` (`owner/repo`,
/// #1730), else its remote `repo_url`. A local-path `repo_url` or no field at
/// all is `None`.
fn holder_identity(s: &ManagedSessionSummary) -> Option<String> {
    let source = s
        .source_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.starts_with('/'));
    match source {
        // A bare `owner/repo` has no host, which the parser would read as
        // its first segment; give it one so both segments survive.
        Some(id) if !is_remote(id) => identity_of(&format!("https://github.com/{id}")),
        Some(id) => identity_of(id),
        None => s
            .repo_url
            .as_deref()
            .filter(|url| is_remote(url))
            .and_then(identity_of),
    }
}

/// The project a launch in `workdir` belongs to: its `origin` remote's
/// `owner/repo` ([`crate::core::git_origin::get_origin_url`]); `None` when
/// there is no origin or git cannot read it.
fn launch_identity(workdir: &Path) -> Option<String> {
    crate::core::git_origin::get_origin_url(workdir)
        .ok()
        .flatten()
        .as_deref()
        .and_then(identity_of)
}

/// Whether `holder` belongs to the same project as a launch in `workdir`
/// (owner ruling D58, 2026-11-08 21:49Z): both `owner/repo` identities are
/// known and equal. Either one unknown answers `false` (fail closed).
/// An unknown identity still matches a holder recorded for `workdir` itself (#12839).
/// Test: `a_stopped_holder_of_another_project_is_refused_10101`,
/// `a_stopped_holder_of_unknown_project_is_refused_10101`,
/// `a_stopped_holder_of_the_same_directory_is_resumed_12839`.
fn same_project(holder: &ManagedSessionSummary, workdir: &Path) -> bool {
    match (holder_identity(holder), launch_identity(workdir)) {
        (Some(a), Some(b)) => a == b,
        // #12839: a record of this very directory is this project's own PM.
        _ => holder_path(holder).is_some_and(|dir| same_dir(dir, workdir)),
    }
}

/// The directory a managed record runs in, if it records one.
fn holder_path(s: &ManagedSessionSummary) -> Option<&str> {
    s.workspace_path.as_deref().or(s.cwd.as_deref())
}

/// The directory a managed record runs in, as an operator reads it.
fn holder_dir(s: &ManagedSessionSummary) -> &str {
    holder_path(s).unwrap_or("an unknown directory")
}

/// Whether two directory strings name the same directory, trailing `/` aside.
fn same_dir(a: &str, b: &Path) -> bool {
    let b = b.to_string_lossy();
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// Whether a holder's tmux session runs, as far as a probe can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Liveness {
    /// `has-session` succeeded.
    Running,
    /// tmux reported no such session or no server.
    Gone,
    /// The probe could not tell; the reason. Treated as possibly live.
    Unknown(String),
}

/// Whether tmux session `name` runs on the server at `socket`.
///
/// What: `has-session` on that server. Exit 0 is [`Liveness::Running`]; exit
/// 1 with tmux's no-session or no-server wording is [`Liveness::Gone`]. A
/// socket that names no server here, a spawn failure or any other answer is
/// [`Liveness::Unknown`], so no caller adopts or offers `--force` on a guess.
/// #14627: also the daemon's probe after a failed kill of a project session.
/// Test: `a_live_or_unknown_legacy_holder_is_warned_before_force_12210`,
/// `launch_refusal_delete_hint_runs_verbatim_12210`.
pub(crate) fn liveness(socket: Option<&Path>, name: &str) -> Liveness {
    let dir = crate::core::tmux_server::ambient_socket_dir();
    let server = match crate::core::tmux_server::server_of_socket(socket, &dir) {
        Ok(server) => server,
        Err(e) => return Liveness::Unknown(e),
    };
    let cmd = crate::core::tmux::TmuxCommand::HasSession {
        name: name.to_owned(),
    };
    let out = match crate::core::tmux::run_tmux_on(
        &crate::core::tmux::resolve_tmux_binary_or_bare(),
        server.as_deref(),
        &cmd,
    ) {
        Ok(out) => out,
        Err(e) => return Liveness::Unknown(format!("tmux could not be run: {e}")),
    };
    if out.status.success() {
        return Liveness::Running;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let gone = [
        "can't find session",
        "no server running",
        "No such file or directory",
    ];
    if out.status.code() == Some(1) && gone.iter().any(|m| stderr.contains(m)) {
        Liveness::Gone
    } else {
        Liveness::Unknown(format!(
            "tmux has-session answered {}: {}",
            out.status,
            stderr.trim()
        ))
    }
}

/// The refusal for a legacy record holding `name` (#10101 D3c).
///
/// Why (#12210): the hint must run as printed, and a pasted `--force` must
/// never kill a live session the operator was not told about.
/// What: a [`Liveness::Gone`] holder gets the paste-ready
/// `tm sessions delete <id> --force`. A running or unknown holder is first
/// named as live, with its directory, an attach command and the other-directory
/// option; only then the delete, stated as killing that session.
/// Test: `a_live_or_unknown_legacy_holder_is_warned_before_force_12210`,
/// `launch_refusal_delete_hint_runs_verbatim_12210`.
fn legacy_refusal(row: &LegacyRow, name: &str, live: &Liveness) -> anyhow::Error {
    let (id, dir) = (&row.id, &row.workdir);
    let status = row.status.as_deref().unwrap_or("unknown");
    let head = format!(
        "tmux session name {name} is already held by session {id} (status {status}, in {dir})"
    );
    let state = match live {
        // #12210: the record id is the form the delete verb accepts, and a
        // holder is never `Stopped`, so the bare delete would refuse it.
        Liveness::Gone => {
            return anyhow::anyhow!(
                "{head}; refusing to launch a second session under it. Its tmux session is \
                 gone: remove the record (`tm sessions delete {id} --force`) or launch from \
                 another directory; the daemon's reaper removes it once it can reach tmux."
            );
        }
        Liveness::Running => "its tmux session is running".to_owned(),
        Liveness::Unknown(why) => {
            format!("its tmux session may still be running (the probe could not tell: {why})")
        }
    };
    let mut attach = crate::core::tmux::shell_attach_command(name);
    if let Some(socket) = row.tmux_socket.as_deref() {
        let quoted = socket.to_string_lossy().replace('\'', r"'\''");
        attach = attach.replacen("tmux ", &format!("tmux -S '{quoted}' "), 1);
    }
    // #12210: warn before any delete command; `--force` kills a live session.
    anyhow::anyhow!(
        "{head}, and {state} in {dir}; refusing to launch a second session under it. To keep \
         it, attach and save its work (`{attach}`), or launch from another directory. \
         `tm sessions delete {id} --force` kills that tmux session and anything running in it."
    )
}

/// Whether `err` is a failure to reach the daemon at all, on either
/// transport (`DaemonCallError::Unreachable`).
fn unreachable(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<DaemonCallError>(),
            Some(DaemonCallError::Unreachable { .. })
        )
    })
}

/// The refusal for a daemon that could not be read, worded for `err`.
fn read_refusal(client: &DaemonClient, name: &str, err: &anyhow::Error) -> anyhow::Error {
    if unreachable(err) {
        anyhow::anyhow!(
            "the tm daemon at {} cannot be reached ({err:#}); refusing to launch session {name} \
             unregistered. Start it with `tm start` and retry (#10101).",
            client.base_url()
        )
    } else {
        anyhow::anyhow!(
            "cannot check whether a session already holds the name {name}: {err:#}; \
             refusing to launch under it (#10101)"
        )
    }
}

impl DaemonClient {
    /// Refuse a launch when the daemon cannot be reached (#10101 D3c).
    ///
    /// Why: a PM the daemon never registered is invisible to every list,
    /// reaper and name check; the owner ruled such a launch refused, before
    /// it writes anything.
    /// What: `GET /health`; a transport failure or a non-success status is
    /// the error.
    ///
    /// # Errors
    ///
    /// The daemon is unreachable or unhealthy.
    ///
    /// Test: `an_unreachable_daemon_refuses_the_claim_10101`,
    /// `connect_refuses_an_unreachable_daemon_before_any_write_10101`.
    pub async fn require_reachable(&self) -> anyhow::Result<()> {
        let probe = async {
            self.get("/health").send().await?.error_for_status()?;
            anyhow::Ok(())
        };
        probe.await.map_err(|e| {
            if unreachable(&e) {
                anyhow::anyhow!(
                    "the tm daemon at {} cannot be reached ({e:#}); refusing to launch a session \
                     it cannot register. Start it with `tm start` and retry (#10101).",
                    self.base_url()
                )
            } else {
                anyhow::anyhow!("the tm daemon at {} is not healthy: {e:#}", self.base_url())
            }
        })
    }

    /// Decide what a fresh launch of `name` in `workdir` may do (#10101).
    ///
    /// Why: one rule for every launch path. A name a live record holds is
    /// refused (Architect ruling 14:47Z); a `Stopped`/`Errored` managed holder
    /// is resumed (owner ruling 17:41Z); a daemon that cannot be read refuses
    /// (fail closed). #13708: a holder whose tmux session is proven gone is
    /// settled first ([`Self::settle_gone`]) and judged as `Stopped`.
    /// What: reads `GET /api/v1/sessions/managed` and `GET /sessions`. A
    /// non-terminal managed holder in any other state, or in a state this
    /// build does not know, refuses; so does a `Stopped`/`Errored` holder of
    /// another `owner/repo`, or of an unknown one recorded for another
    /// directory (D58, #12839). A legacy holder ([`legacy_name_holder`])
    /// refuses ([`legacy_refusal`], worded by its [`liveness`]), unless it is
    /// this same directory's session and runs on its server, which answers
    /// [`LaunchClaim::Running`]. A resumable managed
    /// holder answers [`LaunchClaim::Resume`] when no live legacy record
    /// shares the name. Otherwise [`LaunchClaim::Free`].
    ///
    /// # Errors
    ///
    /// The daemon cannot be reached or read, or a live record holds `name`.
    ///
    /// Test: `a_held_name_refuses_the_launch_before_tmux_or_registration`,
    /// `a_launch_claims_the_name_of_a_session_killed_outside_tm_13708`,
    /// `a_stopped_holder_of_another_project_is_refused_10101`,
    /// `a_live_legacy_record_refuses_the_launch_10101`,
    /// `a_stopped_holder_is_resumed_not_launched_10101`,
    /// `launch_refusal_delete_hint_runs_verbatim_12210` (the hint runs as printed),
    /// `a_live_or_unknown_legacy_holder_is_warned_before_force_12210`.
    pub async fn claim_launch_name(
        &self,
        name: &str,
        workdir: &Path,
    ) -> anyhow::Result<LaunchClaim> {
        let managed = self
            .list_managed_sessions()
            .await
            .map_err(|e| read_refusal(self, name, &e))?;
        let mut holder = name_holder(&managed, name).cloned();
        // #13708: a holder whose tmux session is gone is settled now, before
        // the legacy read, not at the daemon's next reap tick.
        if let Some(held) = &holder
            && settleable(held)
            && same_project(held, workdir)
            && let Some(stopped) = self.settle_gone(&held.id).await
        {
            holder = Some(stopped);
        }
        let legacy = self
            .legacy_rows()
            .await
            .map_err(|e| read_refusal(self, name, &e))?;
        let resume = match holder.as_ref() {
            // #10101: D58 — resumed only for the launch's own owner/repo.
            Some(holder) if resumable(holder) && same_project(holder, workdir) => {
                Some(Box::new(holder.clone()))
            }
            Some(holder) => anyhow::bail!(
                "tmux session name {name} is already held by managed session {} (state {}, \
                 in {}); refusing to launch a second session under it. Stop or rename that \
                 session (`tm session rename`), or launch from another directory.",
                holder.id,
                raw_state(holder),
                holder_dir(holder)
            ),
            None => None,
        };
        if let Some(row) = legacy_name_holder(&legacy, name) {
            let live = liveness(row.tmux_socket.as_deref(), name);
            if resume.is_none() && same_dir(&row.workdir, workdir) && live == Liveness::Running {
                return Ok(LaunchClaim::Running {
                    name: name.to_owned(),
                    socket: row.tmux_socket.clone(),
                });
            }
            // #12210: the delete hint depends on whether the holder is live.
            return Err(legacy_refusal(row, name, &live));
        }
        Ok(resume.map_or(LaunchClaim::Free, LaunchClaim::Resume))
    }

    /// The now-`Stopped` record `id` when the daemon proves its tmux session
    /// is gone (`POST …/{id}/settle`, #13708).
    ///
    /// What: `None` on every other answer — a live or starting session, a tmux
    /// the daemon cannot read, an older daemon without the route — so the
    /// caller judges the holder as it was listed (fail closed).
    /// Test: `a_failed_tmux_probe_never_frees_the_name_13708`,
    /// `a_stopped_holder_is_resumed_not_launched_10101` (a daemon without the route).
    async fn settle_gone(&self, id: &str) -> Option<ManagedSessionSummary> {
        let url = format!("/api/v1/sessions/managed/{id}/settle");
        let resp = self.post(&url).send().await.ok()?;
        resp.error_for_status().ok()?.json().await.ok()
    }

    /// Every row of the legacy registry (`GET /sessions`).
    async fn legacy_rows(&self) -> anyhow::Result<Vec<LegacyRow>> {
        #[derive(Deserialize)]
        struct Body {
            sessions: Vec<LegacyRow>,
        }
        let body: Body = self
            .get("/sessions")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(body.sessions)
    }
}

/// A registration to undo when the launch fails after it (#10101).
///
/// Why: a record left behind names a session that never ran; the failure
/// must say what it left, or leave nothing.
/// What: [`Self::fail`] sends `DELETE /sessions/{id}` and returns `err`
/// extended with the outcome, a tmux session left running included (#14627).
/// No id (the session already existed) undoes nothing.
/// Test: `a_failed_create_removes_the_registration`,
/// `clients_do_not_report_a_kill_that_left_the_session_running_14627`.
pub struct Registered<'a> {
    daemon: &'a DaemonClient,
    id: Option<SessionId>,
}

impl<'a> Registered<'a> {
    /// The registration `id` made through `daemon`.
    pub fn new(daemon: &'a DaemonClient, id: Option<SessionId>) -> Self {
        Self { daemon, id }
    }

    /// Send the DELETE; `Some` is why a tmux session was left running (#14627).
    async fn remove(&self, id: &SessionId) -> anyhow::Result<Option<String>> {
        let resp = self
            .daemon
            .delete(format!("/sessions/{}", id.0))
            .send()
            .await?;
        let body: super::types::RemovedSession = resp.error_for_status()?.json().await?;
        Ok(body.runtime_left_running)
    }

    /// `err`, after removing the registration; the message names what is left.
    pub async fn fail(&self, err: anyhow::Error) -> anyhow::Error {
        let Some(id) = &self.id else {
            return err;
        };
        match self.remove(id).await {
            Ok(None) => anyhow::anyhow!("{err:#}; its registration {} was removed", id.0),
            // #14627: say what the daemon did not end.
            Ok(Some(why)) => {
                anyhow::anyhow!("{err:#}; its registration {} was removed, but {why}", id.0)
            }
            Err(e) => anyhow::anyhow!(
                "{err:#}; its registration {} could not be removed ({e:#}), so the daemon \
                 still lists it",
                id.0
            ),
        }
    }
}

#[cfg(test)]
#[path = "launch_claim_tests.rs"]
mod tests;
