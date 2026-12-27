//! Undo a decommission's index park when the project starts again (#10989).
//!
//! Why: decommission parks the project's trusty-search index with reason
//! `decommissioned` ([`super::index_shutdown`]). A session started for the
//! project afterwards needs that index back — loaded, watched and resolvable —
//! without an operator running `trusty-search project unpark`. The palace
//! needs no step here: trusty-memory reopens an unloaded palace on its next
//! use.
//! What: [`IndexRestore`] reads `search.project.map`, picks the project's
//! parked rows whose reason is `decommissioned` (a park for any other reason
//! is left alone) and sends `search.project.open` for each row's root. #14528:
//! an open clears the park and loads the index without a reindex, which an
//! `search.project.unpark` would queue. An open the daemon does not confirm is
//! [`RestoreState::Failed`]. The session starts in every case, and
//! [`SessionManager::index_warning`] carries the reason to the caller. A park for
//! another reason stays, and the session's own index is asked for its state, so
//! that park, a missing index and a slow one reach the caller the same way.
//! Test: `index_restore_tests.rs`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use trusty_common::search_index::open_project_index_at;
use trusty_common::search_rpc;

use super::index_shutdown::{CALL_TIMEOUT, listening, repo_identity};
use super::manager::SessionManager;
use super::record::{ManagedSessionId, SessionRecord};
use crate::project::{ProjectRegistry, resolve_session_project};

/// Read the project map (pins and parked rows).
pub(crate) const METHOD_MAP: &str = "search.project.map";
/// Clear one index's park and load it; queues no reindex (#14528).
pub(crate) const METHOD_OPEN: &str = search_rpc::METHOD_PROJECT_OPEN;
/// The park reason decommission writes; the only one this module undoes.
pub(crate) const REASON_DECOMMISSIONED: &str = "decommissioned";

/// How long a start waits for the state of its own index (#14528). The launch
/// opened it before or opens it again, so a longer wait only delays the answer.
const OWN_INDEX_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Sessions whose warning is kept; past it the older ones are dropped (#14185).
const MAX_WARNINGS: usize = 256;

fn lock<T>(shared: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the restore did for one session's project (#10989).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RestoreState {
    /// Every decommission-parked index of the project is unparked and ready.
    Unparked {
        /// The unparked index ids.
        ids: Vec<String>,
    },
    /// No index of the project is parked for a decommission.
    NothingParked,
    /// trusty-search is not running, so there was nothing to ask.
    NotRunning,
    /// No call was made: this is a test process.
    Skipped {
        /// Why no call was made.
        reason: String,
    },
    /// #14185: unparked, but the named indexes are empty, stale or unreadable,
    /// and nothing was queued for them. Never reported as restored.
    NotRefreshed {
        /// The indexes that are not ready.
        ids: Vec<String>,
        /// Why, per index.
        warning: String,
    },
    /// The restore failed; the named indexes may still be parked.
    Failed {
        /// The indexes that may still be parked (empty when the map was unread).
        ids: Vec<String>,
        /// What failed.
        error: String,
    },
}

/// Whose parked rows the restore undoes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreTarget {
    /// The project's `owner/repo` identity: a row's `key` when it has one.
    pub identity: Option<String>,
    /// The session checkout: a row whose `root_path` contains it matches.
    pub root: Option<PathBuf>,
}

impl RestoreTarget {
    /// Whether map row `row` is this project's decommission park.
    fn owns(&self, row: &Value) -> bool {
        if row.get("reason").and_then(Value::as_str) != Some(REASON_DECOMMISSIONED) {
            return false;
        }
        let key = row.get("key").and_then(Value::as_str);
        let root = row.get("root_path").and_then(Value::as_str).map(Path::new);
        (self.identity.is_some() && key == self.identity.as_deref())
            || self
                .root
                .as_deref()
                .zip(root)
                .is_some_and(|(session, index)| session.starts_with(index))
    }
}

/// The capability to reopen a project's decommission-parked index.
///
/// Why: as [`super::index_shutdown::IndexShutdown`] — a private constructor
/// so a test process never unparks the operator's live index (#4743).
#[derive(Clone)]
pub struct IndexRestore {
    search: Option<PathBuf>,
}

impl IndexRestore {
    /// Acquire the capability, or `Err(reason)` in a test process.
    pub fn acquire() -> Result<Self, String> {
        if trusty_common::running_under_test_harness() {
            return Err(format!(
                "test process: no trusty-search call made (set {} to override)",
                trusty_common::test_harness::ALLOW_PRODUCTION_ENV
            ));
        }
        Ok(Self {
            search: search_rpc::search_socket().ok(),
        })
    }

    /// The capability against an explicit socket, for tests.
    #[cfg(test)]
    pub(crate) fn at(search: Option<PathBuf>) -> Self {
        Self { search }
    }

    /// Open every index of `target` that a decommission parked.
    ///
    /// What: no daemon is [`RestoreState::NotRunning`]; an unreadable map, or
    /// any open the daemon does not confirm for that very index, is
    /// [`RestoreState::Failed`], naming every id that may still be parked. An
    /// older daemon without the open call is asked nothing that could queue a
    /// reindex, so its index stays parked and is `Failed` too (#14528). An
    /// opened index that is empty or stale is [`RestoreState::NotRefreshed`].
    /// Test: `restore_opens_only_the_projects_decommission_park`,
    /// `an_unconfirmed_open_is_a_failure_naming_the_index`,
    /// `an_opened_index_that_is_not_ready_is_a_warning_14185`.
    pub async fn restore(&self, target: &RestoreTarget) -> RestoreState {
        let socket = match listening(self.search.as_deref()).await {
            Ok(Some(socket)) => socket,
            Ok(None) => return RestoreState::NotRunning,
            // #10989 F4: an unreachable socket cannot tell that nothing is parked.
            Err(error) => {
                return RestoreState::Failed {
                    ids: Vec::new(),
                    error,
                };
            }
        };
        let map = match search_rpc::call_at(socket, METHOD_MAP, json!({}), CALL_TIMEOUT).await {
            Ok(map) => map,
            Err(e) => {
                return RestoreState::Failed {
                    ids: Vec::new(),
                    error: format!("{METHOD_MAP}: {e:#}"),
                };
            }
        };
        let text = |row: &Value, key: &str| row.get(key).and_then(Value::as_str).map(String::from);
        let rows: Vec<(String, String)> = map
            .get("parked")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|row| target.owns(row))
            .filter_map(|row| {
                let id = text(row, "index_id")?;
                Some((id, text(row, "root_path").unwrap_or_default()))
            })
            .collect();
        if rows.is_empty() {
            return RestoreState::NothingParked;
        }
        let ids: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
        let mut failed = Vec::new();
        let mut warned = Vec::new();
        for (id, root) in rows {
            // #14528: an open loads the index and queues no reindex.
            let report = open_project_index_at(socket, Path::new(&root)).await;
            let problem = report.problem();
            if report.opened && report.index_id.as_deref() == Some(id.as_str()) {
                warned.extend(problem.map(|why| (id, why)));
            } else {
                let why = problem.unwrap_or_else(|| {
                    format!("the daemon opened {:?} at {root} instead", report.index_id)
                });
                failed.push((id, why));
            }
        }
        if !failed.is_empty() {
            let (ids, error) = by_index(failed);
            return RestoreState::Failed { ids, error };
        }
        if !warned.is_empty() {
            let (ids, warning) = by_index(warned);
            return RestoreState::NotRefreshed { ids, warning };
        }
        RestoreState::Unparked { ids }
    }

    /// What is wrong with the index of a session that works in `dir`, or `None`
    /// when it is ready or the session has none (#14528).
    ///
    /// Why: the launch opens that index too, but a daemon-started launch wrote
    /// the problem to the daemon log only. An operator's park is one of them.
    /// What: one `search.project.open`, which reindexes nothing and leaves such
    /// a park, bounded by [`OWN_INDEX_WAIT`].
    /// Test: `a_spawn_answers_the_problem_of_its_own_index_14528`.
    async fn own_index_problem(&self, dir: &Path) -> Option<String> {
        let root = crate::core::session_launch::session_search_root(dir)?;
        let unavailable = |why: String| {
            format!(
                "the search index of {} is unavailable: {why}",
                root.display()
            )
        };
        let asked = async {
            match listening(self.search.as_deref()).await {
                Ok(Some(socket)) => open_project_index_at(socket, &root).await.problem(),
                Ok(None) => Some(unavailable("trusty-search is not running".to_string())),
                Err(e) => Some(unavailable(e)),
            }
        };
        match tokio::time::timeout(OWN_INDEX_WAIT, asked).await {
            Ok(problem) => problem,
            Err(_) => Some(unavailable(format!(
                "trusty-search did not answer within {} s",
                OWN_INDEX_WAIT.as_secs()
            ))),
        }
    }
}

/// The ids of `named`, and one text naming each with its reason.
fn by_index(named: Vec<(String, String)>) -> (Vec<String>, String) {
    let text: Vec<String> = named.iter().map(|(id, e)| format!("{id}: {e}")).collect();
    (
        named.into_iter().map(|(id, _)| id).collect(),
        text.join("; "),
    )
}

/// Undo `record`'s project's decommission park, without a reindex.
///
/// Why: #10989 — every spawn and resume reaches this through
/// [`SessionManager::restore_parked_index`], so a project started again after
/// a decommission gets its index back.
/// What: the identity comes from the registry project `record` binds to (its
/// `project_key`, else its `repo_url`), else from `record.repo_url`; the root
/// is the record's workspace, else its cwd. `restore` `Err(reason)` (a test
/// process) is [`RestoreState::Skipped`]. A registry list failure is `Err`.
/// #14528: every state of the index is `Ok`, [`RestoreState::Failed`]
/// included, so no index state stops a session start; the caller reports it
/// ([`RestoreState::warning`]).
/// Test: `decommission_then_spawn_unparks_the_index`,
/// `a_failed_open_is_reported_and_the_session_goes_on_14528`,
/// `an_unread_map_claims_no_parked_index_14185`.
pub async fn restore_for_session(
    registry: &ProjectRegistry,
    record: &SessionRecord,
    restore: Result<IndexRestore, String>,
) -> Result<RestoreState, String> {
    let restore = match restore {
        Ok(cap) => cap,
        Err(reason) => return Ok(RestoreState::Skipped { reason }),
    };
    let projects = registry.list().await.map_err(|e| {
        format!(
            "session {} ({}) is running, but tm could not read the project registry to \
             unpark a decommissioned index (#10989): {e}",
            record.id, record.tmux_name
        )
    })?;
    let session_url = record.repo_url.as_deref().unwrap_or_default();
    let identity = match resolve_session_project(record, &projects) {
        Some(p) => repo_identity(p.project_key.as_deref(), &p.repo_url),
        None => repo_identity(None, session_url),
    };
    let target = RestoreTarget {
        identity,
        root: Some(
            record
                .workspace_path
                .clone()
                .unwrap_or_else(|| record.cwd.clone()),
        ),
    };
    match restore.restore(&target).await {
        RestoreState::NotRunning => {
            tracing::warn!(
                id = %record.id,
                "trusty-search is not running: a decommission park of this project, if any, \
                 stays until the next session start (#10989)"
            );
            Ok(RestoreState::NotRunning)
        }
        state => Ok(state),
    }
}

impl RestoreState {
    /// What the session's owner must be told about this state, if anything.
    ///
    /// Why: Fail-Open Check — a start goes on whatever the index state, so the
    /// state must reach the caller as text (#14185, #14528).
    /// What: an unread map names no index, so no park is claimed.
    /// Test: `a_failed_open_is_reported_and_the_session_goes_on_14528`,
    /// `an_unread_map_claims_no_parked_index_14185`.
    pub(crate) fn warning(&self) -> Option<String> {
        match self {
            Self::NotRefreshed { warning, .. } => Some(warning.clone()),
            Self::Failed { ids, error } if ids.is_empty() => Some(format!(
                "tm could not check whether a decommission parked this project's search \
                 index (#10989): {error}"
            )),
            Self::Failed { ids, error } => Some(format!(
                "this project's search index [{}] is still parked from a decommission or \
                 not loaded (#10989): {error}; run `trusty-search project unpark \
                 <index_id>`",
                ids.join(", ")
            )),
            Self::Unparked { .. }
            | Self::NothingParked
            | Self::NotRunning
            | Self::Skipped { .. } => None,
        }
    }
}

impl SessionManager {
    /// The one post-start restore `spawn_managed` and `resume_managed` call
    /// (#10989 F3): [`restore_for_session`] with this manager's capability.
    ///
    /// #14185: a warning is kept for [`Self::index_warning`] and logged. #14528:
    /// when the restore has none, it is the problem of the session's own index.
    /// Test: `a_resume_after_a_decommission_unparks_the_index`,
    /// `a_spawn_answers_the_problem_of_its_own_index_14528`.
    pub(crate) async fn restore_parked_index(
        &self,
        registry: &ProjectRegistry,
        record: &SessionRecord,
    ) -> Result<RestoreState, String> {
        let cap = IndexRestore::acquire();
        #[cfg(test)]
        let cap = match self.index_restore_socket.get() {
            Some(socket) => Ok(IndexRestore::at(Some(socket.clone()))),
            None => cap,
        };
        let own = cap.as_ref().ok().cloned();
        let restored = restore_for_session(registry, record, cap).await;
        let mut warning = restored.as_ref().ok().and_then(RestoreState::warning);
        if warning.is_none()
            && let Some(own) = own
        {
            let dir = record.workspace_path.as_ref().unwrap_or(&record.cwd);
            warning = own.own_index_problem(dir).await;
        }
        self.note_index_warning(&record.id, warning);
        restored
    }

    /// Keep and log `warning` for session `id`, or drop the one it had (#14185).
    pub(crate) fn note_index_warning(&self, id: &ManagedSessionId, warning: Option<String>) {
        let mut warnings = lock(&self.index_warnings);
        warnings.remove(id);
        if let Some(warning) = warning {
            if warnings.len() >= MAX_WARNINGS {
                warnings.clear();
            }
            tracing::warn!(id = %id, "search index not ready (#14185): {warning}");
            warnings.insert(*id, warning);
        }
    }

    /// Why the last restore for session `id` left its index not ready, for the
    /// route's answer (#14185). `None` after a restore that needs no word.
    /// Test: `a_reactivate_answers_why_the_index_is_not_refreshed_14185`.
    pub(crate) fn index_warning(&self, id: &ManagedSessionId) -> Option<String> {
        lock(&self.index_warnings).get(id).cloned()
    }
}

#[cfg(test)]
#[path = "index_restore_tests.rs"]
pub(crate) mod tests;
