//! Which tmux server a record's session lives on, and the driver that reaches
//! it (#10101, step 4b of #8928).
//!
//! Why: a PM on its workspace's private (`-L`) server is invisible to the
//! default server, and the default server can hold an unrelated session with
//! the same name. A pane query, a teardown or a liveness check that asked the
//! default server would read, signal or count that other session.
//! What: [`record_server`] names a record's server from its stored
//! `tmux_socket`; [`route`] answers the driver aimed at it, or the caller's
//! driver for a default-server record; [`LiveSessions`] is the live set keyed
//! by (server, session). Every failure refuses: an unusable socket path or a
//! driver that cannot reach a named server is `Err`, never the default server.
//! Test: `server_route_tests.rs`, `tmux_route_tests.rs`.

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::manager::{ManagedError, ManagedTmuxDriver};
use super::record::{SessionRecord, StopCause};

/// The `-L` server name `record` lives on; `None` for the default server.
///
/// What: the file name of `record.tmux_socket` (a server's socket is
/// `<socket_dir>/<name>`, `core::tmux_server::server_socket_path`). The
/// directory is not checked: `-L` resolves the name in this process's socket
/// directory.
///
/// # Errors
///
/// [`ManagedError::TmuxUnavailable`] when the path has no UTF-8 file name, so
/// no server can be named for it.
///
/// Test: `a_socket_path_names_its_server`, `an_unnamed_socket_path_refuses`.
pub(crate) fn record_server(record: &SessionRecord) -> Result<Option<String>, ManagedError> {
    socket_server(&record.tmux_name, record.tmux_socket.as_deref())
}

/// [`record_server`] for session `tmux_name` whose socket is `socket`.
fn socket_server(tmux_name: &str, socket: Option<&Path>) -> Result<Option<String>, ManagedError> {
    let Some(socket) = socket else {
        return Ok(None);
    };
    match socket.file_name().and_then(|n| n.to_str()) {
        Some(name) if !name.is_empty() => Ok(Some(name.to_owned())),
        _ => Err(ManagedError::TmuxUnavailable(format!(
            "session '{tmux_name}' records tmux socket {} with no server name; its server \
             cannot be reached",
            socket.display()
        ))),
    }
}

/// A driver for one record's server: the caller's own, or one aimed at a
/// named server.
pub(crate) enum RoutedTmux<'a> {
    /// The record is on the default server.
    Default(&'a dyn ManagedTmuxDriver),
    /// The record is on the named server this driver reaches.
    Named(Arc<dyn ManagedTmuxDriver>),
}

impl RoutedTmux<'_> {
    /// Whether this driver reaches a named server.
    pub(crate) fn is_named(&self) -> bool {
        matches!(self, Self::Named(_))
    }
}

impl<'a> Deref for RoutedTmux<'a> {
    type Target = dyn ManagedTmuxDriver + 'a;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Default(tmux) => *tmux,
            Self::Named(tmux) => tmux.as_ref(),
        }
    }
}

/// The driver that reaches `record`'s server (#10101).
///
/// Why: see the module doc.
/// What: `tmux` itself for a default-server record; otherwise
/// [`ManagedTmuxDriver::on_server`] for [`record_server`]'s name.
///
/// # Errors
///
/// [`ManagedError::TmuxUnavailable`] when the server cannot be named or
/// `tmux` cannot reach a named server. The default server is never used in
/// its place.
///
/// Test: `stopping_a_named_server_record_never_tears_down_the_default_servers_session`,
/// `a_driver_that_cannot_reach_a_named_server_refuses`.
pub(crate) fn route<'a>(
    tmux: &'a dyn ManagedTmuxDriver,
    record: &SessionRecord,
) -> Result<RoutedTmux<'a>, ManagedError> {
    route_to(tmux, &record.tmux_name, record.tmux_socket.as_deref())
}

/// [`route`] for session `tmux_name` whose stored socket is `socket`, for a
/// caller holding the socket but no record (a resume grant, #10101).
///
/// # Errors
///
/// As [`route`].
///
/// Test: `a_resume_rebind_reads_the_claude_on_the_grants_own_server`.
pub(crate) fn route_to<'a>(
    tmux: &'a dyn ManagedTmuxDriver,
    tmux_name: &str,
    socket: Option<&Path>,
) -> Result<RoutedTmux<'a>, ManagedError> {
    let Some(server) = socket_server(tmux_name, socket)? else {
        return Ok(RoutedTmux::Default(tmux));
    };
    // #10101: `-L` resolves `server` in the driver's socket directory, so a
    // record whose socket lives elsewhere (`TMUX_TMPDIR` changed) is refused
    // rather than re-aimed at a same-named server there.
    if !socket_in_dir(socket, tmux.socket_dir().as_deref()) {
        return Err(ManagedError::TmuxUnavailable(format!(
            "session '{tmux_name}' records tmux socket {} outside this process's tmux \
             socket directory; its server cannot be reached by name",
            socket.unwrap_or(Path::new("")).display()
        )));
    }
    tmux.on_server(&server)
        .map(RoutedTmux::Named)
        .ok_or_else(|| {
            ManagedError::TmuxUnavailable(format!(
                "session '{tmux_name}' is on tmux server '{server}', which this driver cannot reach"
            ))
        })
}

/// [`route`] as an owned driver, for a caller that hands the driver on (a
/// runtime adapter, a background task) (#10101).
///
/// # Errors
///
/// As [`route`].
///
/// Test: `a_fresh_launch_creates_its_session_on_the_workspace_server`.
pub(crate) fn route_arc(
    tmux: &Arc<dyn ManagedTmuxDriver>,
    record: &SessionRecord,
) -> Result<Arc<dyn ManagedTmuxDriver>, ManagedError> {
    Ok(match route(tmux.as_ref(), record)? {
        RoutedTmux::Default(_) => Arc::clone(tmux),
        RoutedTmux::Named(named) => named,
    })
}

/// Whether `record`'s session exists on its own server; `false` when the
/// server cannot be reached (#10101).
/// Test: `a_fresh_launch_creates_its_session_on_the_workspace_server`.
pub(crate) fn session_exists_on_own_server(
    tmux: &dyn ManagedTmuxDriver,
    record: &SessionRecord,
) -> bool {
    route(tmux, record).is_ok_and(|t| t.session_exists(&record.tmux_name))
}

/// Whether `record`'s socket sits in `socket_dir`; `None` checks nothing
/// (a driver with no socket directory, i.e. a test fake).
pub(crate) fn in_socket_dir(record: &SessionRecord, socket_dir: Option<&Path>) -> bool {
    socket_in_dir(record.tmux_socket.as_deref(), socket_dir)
}

/// [`in_socket_dir`] for a bare socket path.
fn socket_in_dir(socket: Option<&Path>, socket_dir: Option<&Path>) -> bool {
    match (socket_dir, socket) {
        (Some(dir), Some(socket)) => socket.parent() == Some(dir),
        _ => true,
    }
}

/// The live managed tmux sessions, keyed by (server, session) (#10101).
///
/// What: the default server's names, and each live workspace server's. A
/// record is held only by its own server's set. A server that was live but
/// could not be listed in time is `unknown`: its records read as live.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LiveSessions {
    /// Names on the default server.
    pub(crate) default: HashSet<String>,
    /// Names on each named server that answered, by server name.
    pub(crate) named: HashMap<String, HashSet<String>>,
    /// Live named servers that could not be listed: their sessions' state is
    /// unknown.
    pub(crate) unknown: HashSet<String>,
    /// The workspace server directory could not be read: every named
    /// record's state is unknown.
    pub(crate) named_unlisted: bool,
    /// Where the named servers were listed; `None` checks no record's socket
    /// directory.
    pub(crate) socket_dir: Option<PathBuf>,
    /// Listed named servers whose every session is unmanaged: `named` holds
    /// none of their names, yet the server is up.
    pub(crate) unmanaged_only: HashSet<String>,
    /// When the host last booted, Unix seconds; `None` checks no record's
    /// start against it.
    pub(crate) boot: Option<u64>,
    /// The default server's `<pid>:<start>` identity, read from one of its
    /// live sessions' panes; `None` when unread (#10700).
    pub(crate) default_server: Option<String>,
    /// Each listed named server's `<pid>:<start>` identity, read as
    /// `default_server` is; a server whose identity is unread is absent
    /// (#13883).
    pub(crate) named_servers: HashMap<String, String>,
}

impl LiveSessions {
    /// Whether session `tmux_name`, whose stored socket is `socket`, is live
    /// on that server: [`LiveSet::holds`] for a caller holding a socket but no
    /// managed record (the daemon's legacy registry, #10101).
    /// Test: `live_sessions_hold_a_record_only_on_its_own_server`,
    /// `the_legacy_reaper_judges_a_socket_session_on_its_own_server_10101`.
    pub(crate) fn holds_session(&self, tmux_name: &str, socket: Option<&Path>) -> bool {
        let server = match socket_server(tmux_name, socket) {
            Ok(None) => return self.default.contains(tmux_name),
            Ok(Some(server)) => server,
            Err(_) => return true,
        };
        if self.named_unlisted || self.unknown.contains(&server) {
            return true;
        }
        if socket_in_dir(socket, self.socket_dir.as_deref())
            && let Some(names) = self.named.get(&server)
        {
            return names.contains(tmux_name);
        }
        // Not listed here: alive (or stuck) only if its own socket says so.
        socket.is_some_and(|socket| {
            crate::core::tmux_server::socket_answers(socket, crate::core::tmux_server::PROBE_BUDGET)
                != Some(false)
        })
    }
}

/// A set that answers whether a record's session is live (#10101).
///
/// Why: the dedup planners take a name set from older callers and tests, and
/// a [`LiveSessions`] from the live probe; both must apply the server rule.
pub(crate) trait LiveSet {
    /// Whether `record`'s session is live on `record`'s own server.
    fn holds(&self, record: &SessionRecord) -> bool;

    /// Whether `record`'s whole server is gone (#6194: a lost server is not a
    /// decision about any one session).
    fn server_lost(&self, record: &SessionRecord) -> bool;
}

impl LiveSet for LiveSessions {
    /// What: a listed server holds the names it listed. An `unknown` server,
    /// an unreadable server directory, a socket outside the listed directory
    /// and an unnamable socket all read as live, the direction no caller
    /// destroys on, unless the socket refuses a connection (no server). A
    /// server that was not listed holds nothing, unless its socket answers.
    /// Test: `live_sessions_hold_a_record_only_on_its_own_server`,
    /// `an_unlisted_server_whose_socket_answers_reads_as_live`,
    /// `one_unlistable_server_degrades_only_its_own_records`,
    /// `a_socket_outside_the_socket_dir_is_refused_and_reads_unknown`.
    fn holds(&self, record: &SessionRecord) -> bool {
        self.holds_session(&record.tmux_name, record.tmux_socket.as_deref())
    }

    /// What: the default server is lost when it lists nothing, or when the
    /// record's stored server identity differs from the live default
    /// server's (#10700: a resume recreated the server); an unread identity
    /// on either side checks nothing. A named
    /// server whose state is unknown is never lost. Otherwise, per the
    /// Architect's ruling on #10101: a record started before the last host
    /// boot was lost to the reboot; a listed server is lost when its identity
    /// differs from the record's (#13883: replaced on the same socket path)
    /// or it listed no session of any kind; a server that was not listed is
    /// lost when its socket is still on disk (it crashed), and not when the
    /// socket is gone (it exited cleanly or was killed: a decision, #6194).
    /// Test: `the_reaper_never_stops_a_live_pm_on_a_workspace_server`,
    /// `a_vanished_server_with_no_socket_is_a_deliberate_stop`,
    /// `a_vanished_server_whose_socket_refuses_is_lost`,
    /// `a_record_started_before_the_last_boot_is_lost`,
    /// `a_server_listing_only_unmanaged_sessions_is_not_lost`,
    /// `reap_keeps_sessions_lost_to_a_restarted_default_server_auto_resumable`,
    /// `reap_marks_a_targeted_kill_on_the_same_default_server_deliberate`,
    /// `a_named_server_replaced_on_its_socket_leaves_a_live_servers_record_alone_13883`.
    fn server_lost(&self, record: &SessionRecord) -> bool {
        let server = match record_server(record) {
            // #10700: a record read on an earlier default-server instance lost
            // that server, even when a resume has since started a new one.
            Ok(None) => {
                return self.default.is_empty()
                    || matches!(
                        (record.tmux_server.as_deref(), self.default_server.as_deref()),
                        (Some(was), Some(now)) if was != now
                    );
            }
            Ok(Some(server)) => server,
            Err(_) => return false,
        };
        if self.named_unlisted || self.unknown.contains(&server) {
            return false;
        }
        if self.boot.is_some_and(|boot| started_at(record) < boot) {
            return true;
        }
        if in_socket_dir(record, self.socket_dir.as_deref())
            && let Some(names) = self.named.get(&server)
        {
            // #13883: a server replaced on the same socket path lists under
            // another identity, so the record lost its own server, as a
            // default-server record does (#10700); an unread identity checks
            // nothing.
            if let (Some(was), Some(now)) = (
                record.tmux_server.as_deref(),
                self.named_servers.get(&server),
            ) && was != now.as_str()
            {
                return true;
            }
            return names.is_empty() && !self.unmanaged_only.contains(&server);
        }
        record
            .tmux_socket
            .as_deref()
            .is_some_and(|socket| socket.symlink_metadata().is_ok())
    }
}

/// When `record`'s tmux server started, Unix seconds: the `<pid>:<start>`
/// identity its pane was read on, else the record's creation (#10101).
fn started_at(record: &SessionRecord) -> u64 {
    record
        .tmux_server
        .as_deref()
        .and_then(|id| id.rsplit_once(':'))
        .and_then(|(_, start)| start.parse().ok())
        .unwrap_or_else(|| u64::try_from(record.created_at.timestamp()).unwrap_or(0))
}

impl LiveSet for HashSet<String> {
    /// A bare name set is the default server's: a named-server record is not
    /// in it.
    fn holds(&self, record: &SessionRecord) -> bool {
        record.tmux_socket.is_none() && self.contains(&record.tmux_name)
    }

    /// An empty bare set is a lost default server.
    fn server_lost(&self, _record: &SessionRecord) -> bool {
        self.is_empty()
    }
}

/// The live managed sessions on `tmux`'s default server and on every live
/// workspace server it lists (#10101).
///
/// What: [`super::dedup::live_managed_names_of`] for the default server, then
/// [`observe_workspace_servers`].
///
/// # Errors
///
/// The default server cannot be observed. A workspace server that cannot be
/// observed degrades only its own records (see [`LiveSessions::unknown`]).
///
/// Test: `live_sessions_list_every_workspace_server`,
/// `one_unlistable_server_degrades_only_its_own_records`.
pub(crate) fn live_sessions_of(tmux: &dyn ManagedTmuxDriver) -> Result<LiveSessions, ManagedError> {
    let default = super::dedup::live_managed_names_of(tmux)?;
    Ok(observe_workspace_servers(tmux, default))
}

/// [`LiveSessions`] with `default` as the default server's names and every
/// live workspace server `tmux` lists, each listed within
/// [`crate::core::tmux_server::PROBE_BUDGET`] (#10101).
///
/// What: an unreadable server directory sets `named_unlisted`; a server `tmux`
/// cannot reach, whose listing fails, or that does not answer in time is
/// `unknown`. A listing that outlives the budget keeps its thread until tmux
/// returns, and holds its server: the next observation reads it `unknown`
/// without listing again.
/// Test: `one_unlistable_server_degrades_only_its_own_records`,
/// `a_stuck_workspace_server_is_bounded_and_unknown`.
pub(crate) fn observe_workspace_servers(
    tmux: &dyn ManagedTmuxDriver,
    default: HashSet<String>,
) -> LiveSessions {
    let mut live = LiveSessions {
        default,
        socket_dir: tmux.socket_dir(),
        boot: crate::core::tmux_server::last_host_boot(),
        ..LiveSessions::default()
    };
    let servers = match tmux.workspace_servers() {
        Ok(servers) => servers,
        Err(e) => {
            tracing::warn!("tmux workspace servers unknown: {e}");
            live.named_unlisted = true;
            return live;
        }
    };
    for server in servers {
        let key = live.socket_dir.as_deref().map(|d| d.join(&server));
        match bounded_list(tmux.on_server(&server), key.as_deref()) {
            Some((names, any)) => {
                if names.is_empty() && any {
                    live.unmanaged_only.insert(server.clone());
                }
                live.named.insert(server, names);
            }
            None => {
                tracing::warn!(
                    "tmux server '{server}' could not be listed; its sessions are unknown"
                );
                live.unknown.insert(server);
            }
        }
    }
    live
}

/// The live set the tmux-gone reaper judges records against (#13708: shared
/// with the on-demand settle, so both read one definition of "gone").
///
/// What: [`observe_workspace_servers`] with the default server's identity
/// (#10700) and each listed named server's (#13883), to tell a session lost
/// with an earlier server from one killed on this one. `default` is every
/// session the default server listed.
/// Test: `a_launch_claims_the_name_of_a_session_killed_outside_tm_13708`,
/// `a_named_server_replaced_on_its_socket_leaves_a_live_servers_record_alone_13883`.
pub(crate) fn observe_for_reap(
    tmux: &dyn ManagedTmuxDriver,
    default: HashSet<String>,
) -> LiveSessions {
    let identity = default_server_identity(tmux, &default);
    let mut live = observe_workspace_servers(tmux, default);
    live.default_server = identity;
    let socket_dir = live.socket_dir.clone();
    for (server, names) in &live.named {
        let key = socket_dir.as_deref().map(|d| d.join(server));
        if let Some(identity) = named_server_identity(tmux, server, names, key.as_deref()) {
            live.named_servers.insert(server.clone(), identity);
        }
    }
    live
}

/// Named server `server`'s identity, read from `names`' panes as
/// [`default_server_identity`] reads the default server's, within
/// [`crate::core::tmux_server::PROBE_BUDGET`]; `None` when unread (#13883).
fn named_server_identity(
    tmux: &dyn ManagedTmuxDriver,
    server: &str,
    names: &HashSet<String>,
    key: Option<&Path>,
) -> Option<String> {
    use crate::core::tmux_server::{PROBE_BUDGET, bounded_call, bounded_probe};
    let driver = tmux.on_server(server)?;
    let names = names.clone();
    let read = move || default_server_identity(driver.as_ref(), &names);
    match key {
        Some(key) => bounded_probe(key, PROBE_BUDGET, read),
        None => bounded_call(PROBE_BUDGET, read),
    }
    .flatten()
}

/// What the tmux-gone check concludes about a record (#13883).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoneVerdict {
    /// Its session is live.
    Live,
    /// Its session is gone; stop it with this cause.
    Gone(StopCause),
    /// Its server is lost but not proven dead, so it is held; the reason why.
    Unproven(&'static str),
}

/// What [`gone_verdict`] concludes about `record` against `live` (#13708:
/// shared by the reaper and the settle).
///
/// Why (#6194): a lost tmux SERVER is not N killed sessions. #13883: a held
/// record must say why it is held, or a dead server's record sits `Active`
/// with no trace.
/// What: `Live` when `live` holds the record; `Gone(Deliberate)` when its
/// server is up; `Gone(Unexpected)` when its server is lost and the record's
/// server process is proven dead ([`server_death`], or a record with no
/// identity created before the last host boot); otherwise `Unproven` with
/// [`server_death`]'s reason.
/// Test: `reap_marks_a_targeted_kill_deliberate`,
/// `reap_leaves_a_whole_server_loss_auto_resumable`,
/// `the_reaper_holds_a_record_whose_server_process_lives_on_an_empty_listing_13883`,
/// `the_reaper_holds_a_record_whose_server_process_lives_on_another_identity_13883`,
/// `the_reaper_holds_a_record_with_no_proof_its_server_died_13883`,
/// `the_reaper_stops_an_identityless_record_from_before_the_boot_13883`,
/// `a_lost_record_with_no_proof_its_server_died_is_unproven_13883`,
/// `a_named_server_replaced_on_its_socket_leaves_a_live_servers_record_alone_13883`.
pub(crate) fn gone_verdict(live: &impl LiveSet, record: &SessionRecord) -> GoneVerdict {
    if live.holds(record) {
        return GoneVerdict::Live;
    }
    if !live.server_lost(record) {
        return GoneVerdict::Gone(StopCause::Deliberate);
    }
    match server_death(record.tmux_server.as_deref()) {
        Ok(()) => GoneVerdict::Gone(StopCause::Unexpected),
        // #13883: a record with no identity names no process to test, but no
        // server outlives a reboot; without this it would never be reaped.
        Err(_)
            if record.tmux_server.is_none()
                && crate::core::tmux_server::last_host_boot()
                    .is_some_and(|boot| started_at(record) < boot) =>
        {
            GoneVerdict::Gone(StopCause::Unexpected)
        }
        // #13883: a live server that refuses a connection lists nothing, and a
        // new server on the socket lists another identity; neither proves the
        // record's own server died.
        Err(reason) => GoneVerdict::Unproven(reason),
    }
}

/// The cause to stop `record` with, from [`gone_verdict`]; `None` when it is
/// live or held.
pub(crate) fn gone_cause(live: &impl LiveSet, record: &SessionRecord) -> Option<StopCause> {
    match gone_verdict(live, record) {
        GoneVerdict::Gone(cause) => Some(cause),
        GoneVerdict::Live | GoneVerdict::Unproven(_) => None,
    }
}

/// One `Active` record [`gone_verdict`] holds as `Unproven` (#13883).
///
/// Why: the reaper holds such a record forever unless its server is proven
/// dead, so the operator must be told which record it is and how to clear it.
/// What: the record's id and tmux name, the verdict's reason, and
/// [`clearing_command`]; the reaper's warning and the `tm doctor` row both
/// print [`Self::describe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldLost {
    /// The managed record's id.
    pub(crate) id: String,
    /// Its tmux session name.
    pub(crate) tmux_name: String,
    /// Why its server is not proven dead.
    pub(crate) reason: &'static str,
    /// The command that clears it.
    pub(crate) clear: String,
    /// What the command does beyond stopping, shown after it; empty for a stop.
    pub(crate) clear_note: &'static str,
}

impl HeldLost {
    /// `record`, held for `reason`.
    pub(crate) fn of(record: &SessionRecord, reason: &'static str) -> Self {
        Self {
            id: record.id.to_string(),
            tmux_name: record.tmux_name.clone(),
            reason,
            clear: clearing_command(record),
            clear_note: clearing_note(record),
        }
    }

    /// One line naming the record, the reason and the clearing command.
    /// Test: `a_held_record_names_itself_and_its_clearing_command_13883`.
    pub(crate) fn describe(&self) -> String {
        format!(
            "session {} (tmux '{}') is held Active: its tmux server is lost but not proven \
             dead ({}); if it is gone, clear it with `{}`{}",
            self.id, self.tmux_name, self.reason, self.clear, self.clear_note
        )
    }
}

/// The existing command that clears `record` when [`gone_verdict`] holds it
/// (#13883).
///
/// What: `tm session stop <id>` for an ordinary record: a stop does not ask
/// whether the server died, and a session it cannot find or prove its own
/// moves the record to `Stopped` without signalling anything. A protected
/// record (the Architect's) refuses every verb, so it is `tm fleet init`,
/// whose relaunch rewrites the record under the same id.
/// Test: `tm_session_stop_clears_a_held_record_and_the_doctor_row_13883`,
/// `tm_fleet_init_replaces_a_held_architect_record_13883`.
pub(crate) fn clearing_command(record: &SessionRecord) -> String {
    if record.kind.is_protected() {
        "tm fleet init".to_owned()
    } else {
        format!("tm session stop {}", record.id)
    }
}

/// What [`clearing_command`] does for `record` beyond stopping it (#13883):
/// `tm fleet init` relaunches the Architect session, so the text says so.
/// Test: `a_held_record_names_itself_and_its_clearing_command_13883`.
pub(crate) fn clearing_note(record: &SessionRecord) -> &'static str {
    if record.kind.is_protected() {
        " (relaunches the Architect session)"
    } else {
        ""
    }
}

/// Every `Active` record of `records` that [`gone_verdict`] holds against
/// `live` (#13883: the `tm doctor` row reads the reaper's own verdict).
/// Test: `tm_session_stop_clears_a_held_record_and_the_doctor_row_13883`.
pub(crate) fn held_lost_of(live: &impl LiveSet, records: &[SessionRecord]) -> Vec<HeldLost> {
    records
        .iter()
        .filter(|r| matches!(r.state, super::record::ManagedSessionState::Active))
        .filter_map(|r| match gone_verdict(live, r) {
            GoneVerdict::Unproven(reason) => Some(HeldLost::of(r, reason)),
            GoneVerdict::Live | GoneVerdict::Gone(_) => None,
        })
        .collect()
}

/// Whether the server process a record's `<pid>:<start>` identity names is
/// proven dead (#13708, #13883); see [`server_death`].
/// Test: `an_empty_listing_settles_only_with_a_dead_server_process_13708`,
/// `only_a_well_formed_identity_of_a_dead_process_is_proof_13708`.
pub(crate) fn server_process_is_dead(identity: Option<&str>) -> bool {
    server_death(identity).is_ok()
}

/// `Ok` when the server process a record's `<pid>:<start>` identity names is
/// proven dead; otherwise the reason it is not (#13883).
///
/// What: no identity, an unreadable one, a pid that is no process, and a live
/// process (the server, or a later process with its pid) are not proof,
/// unless the process started before the last host boot: no process outlives
/// a reboot, and its pid may now be another process's.
/// Test: `only_a_well_formed_identity_of_a_dead_process_is_proof_13708`,
/// `a_lost_record_with_no_proof_its_server_died_is_unproven_13883`.
pub(crate) fn server_death(identity: Option<&str>) -> Result<(), &'static str> {
    let Some(identity) = identity else {
        return Err("the record has no tmux server identity");
    };
    let Some((pid, start)) = identity.split_once(':') else {
        return Err("the record's tmux server identity is unreadable");
    };
    // `is_process_alive` reads a pid outside positive `pid_t` as dead.
    let Ok(pid) = pid.parse::<i32>() else {
        return Err("the record's tmux server identity is unreadable");
    };
    if pid <= 0 {
        return Err("the record's tmux server identity names no process");
    }
    let before_boot = start
        .parse::<u64>()
        .ok()
        .zip(crate::core::tmux_server::last_host_boot())
        .is_some_and(|(start, boot)| start < boot);
    if before_boot || !crate::core::process::is_process_alive(pid.unsigned_abs()) {
        Ok(())
    } else {
        Err("the record's tmux server process is still running")
    }
}

/// The live default server's `<pid>:<start>` identity, read from the first
/// of up to three of `names`' panes that answers (#10700).
///
/// Why: a default-server record is lost when its stored identity names an
/// earlier server instance, which only the live identity can show.
/// What: [`super::pane_identity::capture`] per name, in sorted order; `None`
/// when no read succeeds, which leaves the reaper's verdict as before #10700.
/// Test: `reap_marks_a_targeted_kill_on_the_same_default_server_deliberate`.
pub(crate) fn default_server_identity(
    tmux: &dyn ManagedTmuxDriver,
    names: &HashSet<String>,
) -> Option<String> {
    let mut sorted: Vec<&String> = names.iter().collect();
    sorted.sort();
    sorted
        .into_iter()
        .take(3)
        .find_map(|name| super::pane_identity::capture(tmux, name).1)
}

/// The managed names `driver` lists within the probe budget, and whether it
/// listed any session at all; `None` on no driver, an error, expiry, or a
/// listing of `key`'s server still in flight.
///
/// What: #10101 — through [`crate::core::tmux_server::bounded_probe`] keyed on
/// the server's socket, so a hung server holds one blocked listing, never one
/// per call. A driver with no socket directory (a test fake) has no `key` and
/// is only bounded.
/// Test: `a_hung_workspace_server_is_listed_once_across_observations`.
fn bounded_list(
    driver: Option<Arc<dyn ManagedTmuxDriver>>,
    key: Option<&Path>,
) -> Option<(HashSet<String>, bool)> {
    use crate::core::tmux_server::{PROBE_BUDGET, bounded_call, bounded_probe};
    let driver = driver?;
    let list = move || driver.list_sessions();
    let names = match key {
        Some(key) => bounded_probe(key, PROBE_BUDGET, list),
        None => bounded_call(PROBE_BUDGET, list),
    }?
    .ok()?;
    let any = !names.is_empty();
    let managed = names
        .into_iter()
        .filter(|n| crate::core::names::is_managed_session_name(n))
        .collect();
    Some((managed, any))
}

#[cfg(test)]
#[path = "tmux_route_tests.rs"]
mod tests;
