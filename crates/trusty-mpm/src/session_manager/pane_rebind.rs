//! Re-bind a record to its live pane after a tmux server replacement (#9313).
//!
//! Why: liveness and ownership compare a record's `(pane_id, tmux_server)`
//! with tmux (#9004). A replaced tmux server hands every relaunched session a
//! new server pid and new pane ids, so its record reads `stopped` forever
//! while the Claude in the pane keeps running. The #9238 rename follow needs
//! the record's own pane on the record's own server, so it cannot repair this.
//! What: [`SessionManager::rebind_stale_panes`], the automatic pass the boot
//! reconcile and the managed-routes cores run, and
//! [`SessionManager::rebind_session`], the `tm sessions rebind` verb. Both bind
//! a record only to the ONE pane its tmux session holds, and only when no
//! other record claims that pane or name; the automatic pass also needs that
//! pane to sit in the record's project. A rebind writes the record and
//! nothing else: no tmux session is created, killed, renamed or signalled.
//! Test: `pane_rebind_tests.rs`.

use std::collections::HashSet;
use std::path::Path;

use chrono::Utc;
use tracing::{info, warn};

use super::manager::{ManagedError, ManagedTmuxDriver, SessionManager};
use super::pane_identity::{PaneFacts, PaneIdentity};
use super::record::{ManagedSessionId, ManagedSessionState, SessionRecord, StopCause};
use super::rename::validate_session_name;

/// What one rebind found for one record (#9313).
///
/// Why: the verb reports each session as rebound, no match or ambiguous, and
/// the automatic pass logs the same finding.
/// What: `Rebound` carries the binding written; `Current` means the record
/// already names the live pane, and says whether its runtime is stopped;
/// `NoMatch`, `Ambiguous` and `Skipped` carry the reason the record was left
/// as it is.
/// Test: `exactly_one_pane_under_the_name_rebinds_a_stale_server_record`,
/// `a_stopped_record_already_on_its_live_pane_is_not_reactivated`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebindOutcome {
    /// The record now names this session, pane and server, and is `Active`.
    Rebound {
        /// The tmux session the record now names.
        tmux_name: String,
        /// The `%N` pane the record now names.
        pane_id: String,
        /// The `<pid>:<start_time>` server the pane was read on.
        tmux_server: String,
    },
    /// The record already names the live pane on the live server and was
    /// not written (#9313).
    Current {
        /// The record is `Stopped`: its pane lives on but its runtime does
        /// not, so it needs `tm sessions resume`, not a rebind.
        stopped: bool,
    },
    /// No live pane matches; the record is unchanged.
    NoMatch(String),
    /// More than one pane or record matches; the record is unchanged.
    Ambiguous(String),
    /// `--all` left the record alone: its tmux server was not replaced
    /// (#9313).
    Skipped(String),
}

impl RebindOutcome {
    /// The wire label: `rebound`, `current`, `no_match`, `ambiguous` or
    /// `skipped`.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Rebound { .. } => "rebound",
            Self::Current { .. } => "current",
            Self::NoMatch(_) => "no_match",
            Self::Ambiguous(_) => "ambiguous",
            Self::Skipped(_) => "skipped",
        }
    }
}

/// Which caller a rebind runs for; each adds its own gates (#9313, #10442).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RebindMode {
    /// `tm sessions rebind <id>`: the operator decides, so no server or
    /// project gate.
    Manual,
    /// `tm sessions rebind --all`: only a record whose tmux server was
    /// replaced, and only to a pane in its own project.
    ServerReplaced,
    /// #10442: a pane send whose recorded pane is gone. Only an `Active`
    /// record on the live server, and only to a pane in its own project.
    LivePane,
}

/// Whether `record` may be rebound: only `Active` and `Stopped` records
/// describe a session tm would list as running, and (#9850) a rebind writes
/// `Active`, so never one its front gate holds or denied.
fn rebindable(record: &SessionRecord) -> bool {
    matches!(
        record.state,
        ManagedSessionState::Active | ManagedSessionState::Stopped
    ) && record.front_gate_hold().is_none()
}

/// The identity of `pane`, accepted only when tmux echoes that pane in
/// session `target`. Any doubt is `Err`, so it never yields a binding.
fn verified_identity(
    tmux: &dyn ManagedTmuxDriver,
    target: &str,
    pane: &str,
) -> Result<PaneIdentity, ManagedError> {
    let identity = tmux.pane_identity(pane)?;
    // #9004: the same session-name normalisation `pane_identity::capture` uses.
    let expected = trusty_common::tmux::check_session_name(target).ok();
    if identity.pane_id != pane || expected.as_deref() != Some(identity.session_name.as_str()) {
        return Err(ManagedError::TmuxUnavailable(format!(
            "pane {pane} answered as {} in session '{}', not in '{target}'",
            identity.pane_id, identity.session_name
        )));
    }
    Ok(identity)
}

/// The reason another non-terminal record makes binding `id` to `identity`
/// under `target` ambiguous, or `None` when no other record claims either.
fn claimed_elsewhere(
    records: &[SessionRecord],
    id: ManagedSessionId,
    target: &str,
    identity: &PaneIdentity,
) -> Option<String> {
    records
        .iter()
        .filter(|r| r.id != id && !r.state.is_terminal())
        .find_map(|r| {
            let same_pane = r.pane_id.as_deref() == Some(identity.pane_id.as_str())
                && r.tmux_server.as_deref() == Some(identity.server.as_str());
            if same_pane {
                Some(format!(
                    "record {} already holds pane {} on this tmux server",
                    r.id, identity.pane_id
                ))
            } else if r.tmux_name == target {
                Some(format!(
                    "record {} also names tmux session '{target}'",
                    r.id
                ))
            } else {
                None
            }
        })
}

/// The one pane session `target` holds, or the reason there is not one.
enum PaneMatch {
    One(PaneIdentity),
    None(String),
    Many(String),
}

/// Find the single live pane of session `target` (#9313).
///
/// `Err` for any tmux read that fails, so a caller never reads "tmux could
/// not be asked" as "no pane".
fn single_pane(tmux: &dyn ManagedTmuxDriver, target: &str) -> Result<PaneMatch, ManagedError> {
    if !tmux.session_exists_checked(target)? {
        return Ok(PaneMatch::None(format!(
            "no live tmux session is named '{target}'"
        )));
    }
    let panes = tmux.session_pane_ids(target)?;
    match panes.as_slice() {
        [] => Ok(PaneMatch::None(format!(
            "tmux session '{target}' lists no pane"
        ))),
        [pane] => Ok(PaneMatch::One(verified_identity(tmux, target, pane)?)),
        many => Ok(PaneMatch::Many(format!(
            "tmux session '{target}' holds {} panes ({}); tm will not pick one",
            many.len(),
            many.join(", ")
        ))),
    }
}

/// The session facts of `identity`'s pane when its current path lies under
/// the record's `cwd` or `workspace_path`; otherwise why not (#9313).
///
/// Why: a same-named session on a replaced server can belong to another
/// project; binding to it lets idle-stop and `tm sessions stop` signal that
/// foreign session.
/// What: one [`ManagedTmuxDriver::pane_facts`] read BY PANE ID (#10442), so
/// the path is the pane's own, not whatever session holds the name. An
/// unread answer, or one naming a session other than `identity`'s, is a
/// reason too, so doubt never binds.
/// Test: `a_pane_in_another_project_is_not_rebound_automatically`,
/// `a_send_whose_session_pane_is_another_projects_still_refuses`.
fn in_project(
    tmux: &dyn ManagedTmuxDriver,
    record: &SessionRecord,
    identity: &PaneIdentity,
) -> Result<PaneFacts, String> {
    let pane = identity.pane_id.as_str();
    let facts = tmux
        .pane_facts(pane)
        .map_err(|e| format!("tmux did not report the session and path of pane {pane}: {e}"))?;
    if facts.session_id != identity.session_id {
        return Err(format!(
            "pane {pane} answered in session {}, then in {}",
            identity.session_id, facts.session_id
        ));
    }
    let roots: Vec<&Path> = std::iter::once(record.cwd.as_path())
        .chain(record.workspace_path.as_deref())
        .collect();
    if roots
        .iter()
        .any(|root| path_under(&facts.current_path, root))
    {
        return Ok(facts);
    }
    let roots: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
    Err(format!(
        "pane {pane} is in {}, outside the record's {}",
        facts.current_path.display(),
        roots.join(" and ")
    ))
}

/// Why `identity` is not the tmux session instance `record` launched, or
/// `None` when it provably is (#10442).
///
/// Why: tm names sessions `tm-<folder>`, so a dead session's name can be
/// reused by an unmanaged one in the same project; a send must never type
/// into it.
/// What: a record storing a `$N` session id matches only that id, which tmux
/// never reuses within one server. A record storing none (written before the
/// field) matches only a session created no later than the record's
/// `created_at`, which tm stamps after the launch; a relaunched session is
/// newer, so it is refused. Fails closed either way.
/// Test: `a_send_into_a_session_recreated_under_the_same_name_refuses`,
/// `a_legacy_record_reresolves_into_a_session_older_than_itself`.
fn other_instance(
    record: &SessionRecord,
    identity: &PaneIdentity,
    facts: &PaneFacts,
) -> Option<String> {
    let live = identity.session_id.as_str();
    match record.tmux_session_id.as_deref() {
        Some(own) if own == live => None,
        Some(own) => Some(format!(
            "tmux session '{}' is now {live}, not the {own} the record launched; \
             the name was reused",
            identity.session_name
        )),
        None => {
            let launched = record.created_at.timestamp();
            (facts.session_created > launched).then(|| {
                format!(
                    "the record stores no tmux session id, and session {live} was created at \
                     {} (epoch s), after the record's launch at {launched}; the name may have \
                     been reused",
                    facts.session_created
                )
            })
        }
    }
}

/// Whether `path` lies under `root`, compared by component both as given
/// and canonicalised (macOS reports `/tmp` as `/private/tmp`). An empty
/// `root` contains nothing.
fn path_under(path: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    path.starts_with(root) || canonical(path).starts_with(canonical(root))
}

impl SessionManager {
    /// Re-bind one record to the single live pane of its tmux session, or of
    /// `tmux` when given (#9313). Backs `tm sessions rebind`.
    ///
    /// Why: an operator repairs a record the automatic pass will not touch:
    /// a renamed session (`--tmux` names the live one), or a same-server
    /// relaunch, which the automatic pass leaves to an explicit decision.
    /// What: `InvalidState` for a record its front gate holds (#9850), unless
    /// the record is `Active` or `Stopped`, and for a `tmux` name tm cannot
    /// target. `NoMatch` when the session is gone
    /// or lists no pane, `Ambiguous` when it holds two or more panes or
    /// another non-terminal record claims the pane or the name, `Current`
    /// when the record already names the pane on the live server, whatever
    /// its state; that record is not written, so a stopped one stays stopped
    /// with its stop cause. Otherwise writes `tmux_name`, `pane_id`,
    /// `tmux_server` and `Active`. Never launches, kills or signals anything.
    ///
    /// # Errors
    ///
    /// `SessionNotFound` for an unknown id, `InvalidState` as above, and any
    /// tmux or store failure, which leaves the record unchanged.
    /// Test: `the_manual_verb_rebinds_a_renamed_session_to_the_named_tmux_session`,
    /// `two_panes_in_the_session_refuse_the_rebind`,
    /// `a_tmux_error_in_the_manual_verb_changes_nothing`,
    /// `a_stopped_record_already_on_its_live_pane_is_not_reactivated`,
    /// `a_store_write_failure_leaves_the_record_unchanged`,
    /// `the_manual_rebind_refuses_a_record_its_front_gate_denied`,
    /// `rebind_still_moves_a_record_whose_front_gate_approved`.
    pub async fn rebind_session(
        &self,
        id: &ManagedSessionId,
        tmux: Option<&str>,
    ) -> Result<RebindOutcome, ManagedError> {
        self.rebind_one(id, tmux, RebindMode::Manual).await
    }

    /// `tm sessions rebind --all`'s per-record rebind (#9313).
    ///
    /// Why: a fleet-wide verb must not move a record the automatic pass would
    /// leave alone; a same-server pane change is a decision per session.
    /// What: [`Self::rebind_session`] with no `--tmux`, answering `Skipped`
    /// for a record with no recorded tmux server or one on the live server.
    ///
    /// # Errors
    ///
    /// As [`Self::rebind_session`].
    /// Test: `rebind_all_leaves_a_same_server_fleet_unchanged`.
    pub async fn rebind_if_server_replaced(
        &self,
        id: &ManagedSessionId,
    ) -> Result<RebindOutcome, ManagedError> {
        self.rebind_one(id, None, RebindMode::ServerReplaced).await
    }

    /// Re-resolve an `Active` record whose recorded pane is gone to the one
    /// live pane its own tmux session holds (#10442).
    ///
    /// Why: a relaunch or respawn inside the same tmux session gives the
    /// agent a new `%N`; the record keeps the dead one and every send is
    /// refused while the agent runs.
    /// What: [`Self::rebind_session`] with no `--tmux`, plus four gates: the
    /// record is `Active`, it captured a tmux server and that server is the
    /// live one, the pane's current path lies under the record's `cwd`
    /// or `workspace_path`, and the session is the instance the record
    /// launched (`other_instance`). Any other case answers without a write.
    ///
    /// # Errors
    ///
    /// As [`Self::rebind_session`].
    /// Test: `a_send_to_a_stale_pane_reresolves_the_live_pane_and_delivers`,
    /// `a_send_to_a_session_with_a_sibling_pane_still_refuses`,
    /// `a_send_whose_session_pane_is_another_projects_still_refuses`,
    /// `a_send_into_a_session_recreated_under_the_same_name_refuses`.
    pub(crate) async fn reresolve_live_pane(
        &self,
        id: &ManagedSessionId,
    ) -> Result<RebindOutcome, ManagedError> {
        self.rebind_one(id, None, RebindMode::LivePane).await
    }

    /// The shared body of [`Self::rebind_session`] and
    /// [`Self::rebind_if_server_replaced`] and [`Self::reresolve_live_pane`];
    /// `mode` adds each caller's gates.
    async fn rebind_one(
        &self,
        id: &ManagedSessionId,
        tmux: Option<&str>,
        mode: RebindMode,
    ) -> Result<RebindOutcome, ManagedError> {
        let record = self.get(id).await?;
        // #9850: refused first, so the error names the front gate.
        record.refuse_front_gate_hold("rebind")?;
        if !rebindable(&record) {
            return Err(ManagedError::InvalidState(
                id.to_string(),
                format!(
                    "a {} record cannot be rebound; only active or stopped records can",
                    record.state
                ),
            ));
        }
        // #10442: a send never reactivates a stopped record.
        if mode == RebindMode::LivePane && record.state != ManagedSessionState::Active {
            return Ok(RebindOutcome::Skipped(format!(
                "a {} record is not re-resolved by a send",
                record.state
            )));
        }
        // #9313: the automatic pass never rebinds a record with no server.
        if mode != RebindMode::Manual && record.tmux_server.is_none() {
            return Ok(RebindOutcome::Skipped(format!(
                "the record captured no tmux server, so no replacement can be seen; \
                 `tm sessions rebind {id}` rebinds it by hand"
            )));
        }
        let target = match tmux {
            Some(name) => validate_session_name(name)
                .map_err(|why| ManagedError::InvalidState(id.to_string(), why))?,
            None => record.tmux_name.clone(),
        };
        // See #10101: read and rebind on the record's own server.
        let tmux = super::tmux_route::route(self.tmux.as_ref(), &record)?;
        let identity = match single_pane(&*tmux, &target)? {
            PaneMatch::One(identity) => identity,
            PaneMatch::None(why) => return Ok(RebindOutcome::NoMatch(why)),
            PaneMatch::Many(why) => return Ok(RebindOutcome::Ambiguous(why)),
        };
        // #9313: a record already on the live pane is never written, so a
        // stopped one keeps its state and stop cause.
        let same_server = record.tmux_server.as_deref() == Some(identity.server.as_str());
        if same_server && record.pane_id.as_deref() == Some(identity.pane_id.as_str()) {
            return Ok(RebindOutcome::Current {
                stopped: record.state == ManagedSessionState::Stopped,
            });
        }
        // #9313: `--all` takes the automatic pass's server gate.
        if mode == RebindMode::ServerReplaced && same_server {
            return Ok(RebindOutcome::Skipped(format!(
                "the record is on the live tmux server; `tm sessions rebind {id}` \
                 binds it to pane {} by hand",
                identity.pane_id
            )));
        }
        // #10442: a send re-resolves a pane change on the record's own server
        // only; a replaced server is the automatic pass's.
        if mode == RebindMode::LivePane && !same_server {
            return Ok(RebindOutcome::Skipped(format!(
                "pane {} is on tmux server {}, not the record's",
                identity.pane_id, identity.server
            )));
        }
        // #9313: `--all` and (#10442) a send take the project gate.
        if mode != RebindMode::Manual {
            let facts = match in_project(&*tmux, &record, &identity) {
                Ok(facts) => facts,
                Err(why) => return Ok(RebindOutcome::NoMatch(why)),
            };
            // #10442: a send binds only the session instance the record launched.
            if mode == RebindMode::LivePane
                && let Some(why) = other_instance(&record, &identity, &facts)
            {
                return Ok(RebindOutcome::NoMatch(why));
            }
        }
        self.write_rebind(&record, &target, &identity).await
    }

    /// The automatic rebind the boot reconcile and the managed-routes cores
    /// run (#9313).
    ///
    /// Why: after a tmux server replacement every hand-relaunched session
    /// would otherwise list `stopped` until an operator rebinds it.
    /// What: one `list-sessions`. Then, for each `Active` or `Stopped` record
    /// its front gate does not hold (#9850)
    /// whose `tmux_name` is live and that captured a `tmux_server`: when the
    /// live server differs from the recorded one, rebind it to the session's
    /// single pane as [`Self::rebind_session`] does, but only when that
    /// pane's current path lies under the record's `cwd` or
    /// `workspace_path` (#9313); otherwise `NoMatch`. A record on the live
    /// server is left alone, so a same-server pane change is the manual
    /// verb's decision. So is the Architect's while its automatic restart is
    /// open (#14511). The live server is read once per pass. Every tmux or
    /// store failure is logged and leaves that record unchanged. Returns
    /// every record it examined as stale, with its outcome.
    /// Test: `exactly_one_pane_under_the_name_rebinds_a_stale_server_record`,
    /// `no_pane_under_the_name_leaves_the_record_unchanged`,
    /// `two_panes_in_the_session_refuse_the_rebind`,
    /// `a_pane_list_error_leaves_that_record_unchanged_and_rebinds_the_rest`,
    /// `a_pane_identity_error_in_the_automatic_pass_changes_nothing`,
    /// `a_pane_in_another_project_is_not_rebound_automatically`,
    /// `boot_reconcile_rebinds_and_lists_the_session_active_without_a_launch_or_kill`,
    /// `the_automatic_rebind_skips_a_record_its_front_gate_denied`,
    /// `the_automatic_rebind_waits_for_an_open_architect_restart_14511`,
    /// `rebind_still_moves_a_record_whose_front_gate_approved`.
    pub async fn rebind_stale_panes(&self) -> Vec<(ManagedSessionId, RebindOutcome)> {
        let live: HashSet<String> = match self.tmux.list_sessions() {
            Ok(names) => names.into_iter().collect(),
            Err(e) => {
                warn!("pane rebind skipped: tmux could not be listed ({e}) (#9313)");
                return Vec::new();
            }
        };
        let mut live_server: Option<String> = None;
        let mut results = Vec::new();
        for record in self.list().await {
            let Some(recorded) = record.tmux_server.as_deref() else {
                continue;
            };
            // #9850: `rebindable` skips a record its front gate holds.
            // See #10101: `live` is the default server's; a named-server
            // record is never matched against it.
            if !rebindable(&record)
                || record.tmux_socket.is_some()
                || !live.contains(&record.tmux_name)
            {
                continue;
            }
            if live_server.as_deref() == Some(recorded) {
                continue;
            }
            // #14511: a launch that is still under way may yet kill its session.
            if self.architect_restart_open(&record) {
                continue;
            }
            let outcome = match self.stale_outcome(&record, &mut live_server).await {
                Ok(Some(outcome)) => outcome,
                Ok(None) => continue,
                Err(e) => {
                    warn!(id = %record.id, name = %record.tmux_name, "pane rebind: tmux could not be read ({e}); record left as is (#9313)");
                    continue;
                }
            };
            match &outcome {
                RebindOutcome::NoMatch(why)
                | RebindOutcome::Ambiguous(why)
                | RebindOutcome::Skipped(why) => {
                    warn!(id = %record.id, name = %record.tmux_name, "pane rebind: {why}; record left as is (#9313)");
                }
                RebindOutcome::Rebound { .. } | RebindOutcome::Current { .. } => {}
            }
            results.push((record.id, outcome));
        }
        results
    }

    /// One record's automatic-pass outcome: `None` when its recorded server
    /// is the live one, so nothing was replaced.
    async fn stale_outcome(
        &self,
        record: &SessionRecord,
        live_server: &mut Option<String>,
    ) -> Result<Option<RebindOutcome>, ManagedError> {
        let name = record.tmux_name.as_str();
        let panes = self.tmux.session_pane_ids(name)?;
        let Some(first) = panes.first() else {
            return Ok(Some(RebindOutcome::NoMatch(format!(
                "tmux session '{name}' lists no pane"
            ))));
        };
        let identity = verified_identity(self.tmux.as_ref(), name, first)?;
        *live_server = Some(identity.server.clone());
        if record.tmux_server.as_deref() == Some(identity.server.as_str()) {
            return Ok(None);
        }
        if panes.len() > 1 {
            return Ok(Some(RebindOutcome::Ambiguous(format!(
                "tmux session '{name}' holds {} panes ({}); tm will not pick one",
                panes.len(),
                panes.join(", ")
            ))));
        }
        // #9313: a same-named session on the new server may be another project's.
        if let Err(why) = in_project(self.tmux.as_ref(), record, &identity) {
            return Ok(Some(RebindOutcome::NoMatch(why)));
        }
        self.write_rebind(record, name, &identity).await.map(Some)
    }

    /// Write the binding under one store write guard, only when no other
    /// record claims the pane or name and `before` is still the stored
    /// record. Changes the record and nothing else; a failed write puts the
    /// prior record back in the store's cache (#9313). It clears the stop
    /// cause, except a run's own end (#13833).
    /// Test: `a_record_changed_mid_rebind_is_left_as_the_other_writer_left_it`,
    /// `a_pane_another_record_holds_refuses_a_tmux_rebind`,
    /// `a_store_write_failure_leaves_the_record_unchanged`,
    /// `a_rebind_keeps_a_finished_run_completed`.
    async fn write_rebind(
        &self,
        before: &SessionRecord,
        target: &str,
        identity: &PaneIdentity,
    ) -> Result<RebindOutcome, ManagedError> {
        let mut store = self.store.write().await;
        let records = store.all().await?;
        if let Some(why) = claimed_elsewhere(&records, before.id, target, identity) {
            return Ok(RebindOutcome::Ambiguous(why));
        }
        let Some(stored) = records.into_iter().find(|r| r.id == before.id) else {
            return Err(ManagedError::SessionNotFound(before.id.to_string()));
        };
        let unchanged = stored.state == before.state
            && stored.tmux_name == before.tmux_name
            && stored.pane_id == before.pane_id
            && stored.tmux_server == before.tmux_server
            && stored.tmux_session_id == before.tmux_session_id;
        if !unchanged {
            return Ok(RebindOutcome::NoMatch(
                "the record changed while it was being rebound".to_string(),
            ));
        }
        let mut updated = stored.clone();
        updated.tmux_name = target.to_owned();
        updated.pane_id = Some(identity.pane_id.clone());
        updated.tmux_server = Some(identity.server.clone());
        // #10442: the instance a later send must find again.
        updated.tmux_session_id = Some(identity.session_id.clone());
        let reactivated = updated.state != ManagedSessionState::Active;
        if reactivated {
            updated.set_lifecycle_state(ManagedSessionState::Active, Utc::now());
        }
        // #13833: an ended run keeps its cause, as boot reconcile's live
        // arm does; the live pane is an idle shell, so the reaper must not
        // stamp it `Unexpected` and the sweep must not run it again.
        if !updated.stop_cause.is_some_and(StopCause::is_run_end) {
            updated.stop_cause = None;
        }
        if let Err(e) = store.upsert(updated).await {
            // #9313: `upsert` caches the record before its save fails; put the
            // prior one back so a later save cannot persist this rebind.
            if let Err(revert) = store.upsert(stored).await {
                warn!(id = %before.id, "pane rebind: the prior record could not be re-saved ({revert}) (#9313)");
            }
            return Err(e.into());
        }
        drop(store);
        if reactivated {
            self.bump_residency_generation();
        }
        info!(
            id = %before.id,
            from_name = %before.tmux_name,
            from_pane = ?before.pane_id,
            from_server = ?before.tmux_server,
            to_name = %target,
            to_pane = %identity.pane_id,
            to_server = %identity.server,
            "pane rebind: record now names the live pane; the session was not touched (#9313)"
        );
        Ok(RebindOutcome::Rebound {
            tmux_name: target.to_owned(),
            pane_id: identity.pane_id.clone(),
            tmux_server: identity.server.clone(),
        })
    }
}

#[cfg(test)]
#[path = "pane_rebind_tests.rs"]
mod tests;
