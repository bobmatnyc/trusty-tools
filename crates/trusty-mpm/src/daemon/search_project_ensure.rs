//! The first search index of a newly registered project (#10531, #14528).
//!
//! Why: the owner's rule is "build the initial index at registration and keep
//! session warming load-only", so this is where tm creates a project's index
//! and queues its first build. Registration is bookkeeping and must never fail
//! on the search daemon.
//! What: [`first_index`] opens the project's index. Only when the project is
//! new AND the daemon has no index at its root does it call
//! `search.project.ensure`, which creates the index and queues one build; of
//! two concurrent calls the daemon lets one create. An already registered
//! project gets a report, never a build. Every outcome is logged, and a
//! registration waits [`REPORT_WAIT`] to answer a problem (#14185), which names
//! `trusty-search index <root>`. A host-state-gated or test process sends
//! nothing.
//! Repair: a build that was accepted and then failed leaves an empty index. The
//! next session start and `tm doctor` report it; that command builds it.
//! Test: `search_project_ensure_tests.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use trusty_common::search_index::{ProjectIndexState, open_project_index_at};

use crate::daemon::search_rpc::{self, CODE_CONFLICT, SearchRpcError};
use crate::project::Project;

/// Bound on the one `search.project.ensure` call.
///
/// A create can wait on the embedder gate, so this is longer than a probe.
const ENSURE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `tm connect` waits for a new project's index: the process may exit
/// afterwards, and a dropped call may never reach the create (#14528).
const CLIENT_WAIT: Duration = Duration::from_secs(60);

/// How long a registration waits to report the outcome (#14185). Under the tm
/// client's 10 s request bound; the call itself goes on past it.
pub(crate) const REPORT_WAIT: Duration = Duration::from_secs(3);

/// Who registers the project whose index is asked for (#14528).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Registration {
    /// The user registered a project tm did not know.
    New,
    /// The user registered a project tm already knows.
    Repeat,
    /// A session start wrote the project's first row.
    SessionStart,
}

impl Registration {
    /// A user's registration; `new` says it wrote the project's first row.
    pub(crate) fn by_user(new: bool) -> Self {
        if new { Self::New } else { Self::Repeat }
    }

    /// Whether this registration wrote the project's first row.
    fn is_new(self) -> bool {
        self != Self::Repeat
    }
}

/// What one `search.project.ensure` call came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EnsureOutcome {
    /// Nothing was created: the project was registered before, or its index
    /// already exists (#14528). `problem` is set when that index is not ready.
    Reported {
        /// What the open said is wrong, with the command that repairs it.
        problem: Option<String>,
    },
    /// Nothing was asked: tm has no checkout to index (#14528).
    NoCheckout {
        /// What is missing.
        why: &'static str,
    },
    /// The daemon answered with an index.
    Ensured {
        /// The project's index id.
        index_id: String,
        /// `true` when this call registered it.
        created: bool,
    },
    /// The index exists, but its reindex was refused (#14185).
    NotReindexed {
        /// The project's index id.
        index_id: String,
        /// The daemon's `reindex_error`.
        error: String,
    },
    /// The daemon refused; for an overlap, `overlapping_index_id` names the
    /// index in the way.
    Refused {
        /// The daemon's JSON-RPC code.
        code: i64,
        /// The daemon's message.
        message: String,
        /// `data.overlapping_index_id`, when the refusal carried one.
        overlapping_index_id: Option<String>,
    },
    /// No answer: the daemon is down, timed out or broke the frame.
    Unreachable(String),
}

/// Make the one bounded call and classify it.
///
/// Why: separated from the spawn so the wire and the classification are
/// testable against a mock socket.
/// What: sends `{project_key, name, root}`; a result without `index_id` is
/// `Unreachable` ("answered without an index id"), never `Ensured`. A non-null
/// `reindex_error` is `NotReindexed` (#14185).
/// Test: `ensure_call_sends_the_wire_shape_and_reads_the_index_id`,
/// `an_overlap_refusal_names_the_overlapping_index`,
/// `a_dead_socket_is_unreachable`,
/// `a_refused_reindex_is_a_problem_the_caller_sees_14185`.
pub(crate) async fn ensure_call(
    socket: &Path,
    project_key: &str,
    name: &str,
    root: &Path,
    timeout: Duration,
) -> EnsureOutcome {
    let params = trusty_common::search_rpc::ensure_project_params(project_key, name, root, None);
    match search_rpc::call_at(
        socket,
        trusty_common::search_rpc::METHOD_PROJECT_ENSURE,
        params,
        timeout,
    )
    .await
    {
        Ok(body) => match body.get("index_id").and_then(Value::as_str) {
            // #14185: an index nothing populates is not an ensured one.
            Some(id) if !body["reindex_error"].is_null() => EnsureOutcome::NotReindexed {
                index_id: id.to_string(),
                error: body["reindex_error"].to_string(),
            },
            Some(id) => EnsureOutcome::Ensured {
                index_id: id.to_string(),
                created: body
                    .get("created")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
            None => EnsureOutcome::Unreachable("answered without an index id".to_string()),
        },
        Err(e) => match e.downcast_ref::<SearchRpcError>() {
            Some(rpc) => EnsureOutcome::Refused {
                code: rpc.code,
                message: rpc.message.clone(),
                overlapping_index_id: rpc
                    .data
                    .as_ref()
                    .and_then(|d| d.get("overlapping_index_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
            None => EnsureOutcome::Unreachable(format!("{e:#}")),
        },
    }
}

/// Open `root`'s index, and create it only for a new project that has none
/// (#14528).
///
/// Why: see the module doc.
/// What: only a registration that wrote the project's first row creates.
/// `NotListed` (a daemon that predates the open call) counts as missing;
/// `NotLoaded` does not, so an index that is only unloaded is left alone. An open
/// with no usable answer creates nothing. A parked index is unparked through the
/// same ensure when a user registers the project, and only reported when a
/// session start does.
/// Test: `a_first_registration_builds_once_and_a_repeat_builds_nothing_14528`,
/// `concurrent_first_registrations_build_once_14528`,
/// `a_registered_project_without_an_index_is_reported_not_built_14528`,
/// `a_first_registration_leaves_an_unloaded_index_alone_14528`,
/// `only_a_users_registration_ends_an_operator_park_14528`.
pub(crate) async fn first_index(
    socket: &Path,
    project_key: &str,
    name: &str,
    root: &Path,
    by: Registration,
) -> EnsureOutcome {
    let found = open_project_index_at(socket, root).await;
    match &found.state {
        ProjectIndexState::NotIndexed | ProjectIndexState::NotListed if by.is_new() => {
            ensure_call(socket, project_key, name, root, ENSURE_TIMEOUT).await
        }
        ProjectIndexState::Parked(_) if by != Registration::SessionStart => {
            ensure_call(socket, project_key, name, root, ENSURE_TIMEOUT).await
        }
        ProjectIndexState::Unavailable(why) if by.is_new() && found.index_id.is_none() => {
            EnsureOutcome::Unreachable(why.clone())
        }
        _ => EnsureOutcome::Reported {
            problem: found.problem(),
        },
    }
}

/// Log an outcome at the level its meaning earns. Never raises.
fn report(project: &str, outcome: &EnsureOutcome) {
    match outcome {
        EnsureOutcome::Reported { problem: None } => {
            tracing::debug!(project, "#14528: the project's search index already exists");
        }
        EnsureOutcome::Reported { problem: Some(why) } => {
            tracing::warn!(project, "#14528: nothing was built at registration: {why}");
        }
        EnsureOutcome::NoCheckout { why } => {
            tracing::warn!(project, "#14528: no search index was built: {why}");
        }
        EnsureOutcome::Ensured { index_id, created } => tracing::info!(
            project,
            index_id,
            created,
            "#10531: trusty-search index ensured at project registration"
        ),
        EnsureOutcome::NotReindexed { index_id, error } => tracing::warn!(
            project,
            index_id,
            "#14185: trusty-search queued no reindex for the project's index: {error}"
        ),
        EnsureOutcome::Refused {
            code,
            message,
            overlapping_index_id,
        } => tracing::warn!(
            project,
            code,
            conflict = *code == CODE_CONFLICT,
            overlapping_index_id = overlapping_index_id.as_deref().unwrap_or(""),
            "#10531: trusty-search refused the project's index: {message}"
        ),
        // #14528: nothing creates the index later, so this is a warning.
        EnsureOutcome::Unreachable(why) => tracing::warn!(
            project,
            "#10531: trusty-search did not answer ({why}); the project has no index until \
             `trusty-search index` runs — `tm doctor` reports search_project_no_index"
        ),
    }
}

/// What the registering caller must be told about `outcome`, if anything.
///
/// Why: #14185 — the outcome went to the daemon log only, so a registration
/// whose index was refused looked complete. #14528: nothing builds the index
/// later, so the text names the command that does.
/// Test: `a_refused_reindex_is_a_problem_the_caller_sees_14185`,
/// `a_first_registration_with_no_checkout_says_no_index_was_built_14528`.
fn problem(outcome: &EnsureOutcome, root: &Path) -> Option<String> {
    let fix = format!("run `trusty-search index {}` to build it", root.display());
    match outcome {
        EnsureOutcome::Reported { problem } => problem.clone(),
        EnsureOutcome::NoCheckout { why } => Some(format!(
            "no search index was built: {why}; run `trusty-search index <path>` with the path of \
             its checkout to build it"
        )),
        EnsureOutcome::Ensured { .. } => None,
        EnsureOutcome::NotReindexed { index_id, error } => Some(format!(
            "search index {index_id} exists, but no reindex was queued: {error}; {fix}"
        )),
        EnsureOutcome::Refused { message, .. } => Some(format!(
            "the project has no search index: trusty-search refused it: {message}; {fix}"
        )),
        EnsureOutcome::Unreachable(why) => Some(format!(
            "the project has no search index: trusty-search did not answer: {why}; {fix}"
        )),
    }
}

/// A [`first_index`] call that runs on its own task.
pub(crate) struct RunningEnsure {
    /// The checkout it asks for; empty when there is none.
    root: PathBuf,
    task: tokio::task::JoinHandle<EnsureOutcome>,
}

/// Wait at most `wait` for a running call and answer its [`problem`] (#14185).
///
/// What: `None` when nothing was sent or the index is there. A call still
/// running at the bound is reported as unconfirmed and left to finish; its
/// outcome then goes to the log.
/// Test: `an_ensure_that_does_not_settle_is_reported_unconfirmed_14185`.
pub(crate) async fn settled(running: Option<RunningEnsure>, wait: Duration) -> Option<String> {
    let RunningEnsure { root, task } = running?;
    match tokio::time::timeout(wait, task).await {
        Ok(Ok(outcome)) => problem(&outcome, &root),
        Ok(Err(e)) => Some(format!("the search index request failed: {e}")),
        Err(_) => Some(format!(
            "trusty-search has not confirmed the project's index after {} s; the \
             outcome will be in the tm daemon log. If the index stays missing, run \
             `trusty-search index {}`",
            wait.as_secs(),
            root.display()
        )),
    }
}

/// Start [`first_index`] for `project` at `root`, without waiting for it.
///
/// Why: every registration path starts the call here, so none can diverge.
/// What: `by` as in [`first_index`]. `None`, with nothing sent, when the
/// process is a test harness, the host-state gate refuses `framework_root`, a
/// known project has no `root`, or it is decommissioned or archived: only a
/// session start revives its index (#11969). A new project with no `root` is
/// `NoCheckout`, with nothing sent. A missing socket is `Unreachable`.
/// Test: `a_first_registration_with_no_checkout_says_no_index_was_built_14528`,
/// `finish_registration_reports_a_refused_index_14185`,
/// `a_repeated_registration_of_a_decommissioned_project_sends_nothing_14528`.
pub(crate) fn spawn_first_index(
    framework_root: &Path,
    project: &Project,
    root: Option<PathBuf>,
    by: Registration,
) -> Option<RunningEnsure> {
    if trusty_common::running_under_test_harness() {
        return None;
    }
    let gate = crate::core::host_state_gate::host_state_access_for_root(framework_root);
    if let Some(reason) = gate.skip_reason() {
        tracing::debug!("#10531: no search index asked for — {reason}");
        return None;
    }
    if !by.is_new() && (root.is_none() || project.is_decommissioned() || project.is_archived()) {
        return None;
    }
    let (name, key) = (
        project.name.clone(),
        project.project_key.clone().unwrap_or_default(),
    );
    let at = root.clone();
    let task = tokio::spawn(async move {
        let outcome = match (&at, search_rpc::search_socket()) {
            // #14528: a project registered by URL before it is cloned.
            (None, _) if key.trim().is_empty() => EnsureOutcome::NoCheckout {
                why: "the project has no project key",
            },
            (None, _) => EnsureOutcome::NoCheckout {
                why: "tm found no local checkout of the project",
            },
            (Some(at), Ok(socket)) if socket.exists() => {
                first_index(&socket, &key, &name, at, by).await
            }
            (_, Ok(_)) => EnsureOutcome::Unreachable("it is not running".to_string()),
            (_, Err(e)) => EnsureOutcome::Unreachable(format!("{e:#}")),
        };
        report(&name, &outcome);
        outcome
    });
    let root = root.unwrap_or_default();
    Some(RunningEnsure { root, task })
}

/// [`spawn_first_index`] for the row a session start just registered (#14528).
///
/// Why: a session start creates nothing for a project it already knows; a row
/// it wrote itself is a registration like any other.
/// What: reads row `name` back for its key and checkout. An unreadable row is
/// the `Err` text.
/// Test: `only_the_session_start_that_registers_a_project_builds_its_index_14528`.
pub(crate) fn spawn_for_new_row(
    framework_root: &Path,
    name: &str,
) -> Result<Option<RunningEnsure>, String> {
    let dir = crate::project::registry_data_dir_under(framework_root);
    let row = crate::project::store::read_projects(&dir)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| "its new row is gone".to_string())?;
    let root = plan(&row);
    let by = Registration::SessionStart;
    Ok(spawn_first_index(framework_root, &row, root, by))
}

/// The line `tm connect` prints about the index of project `name`, which it
/// just registered; `None` when its first build is queued or nothing was asked
/// (#14528).
///
/// Test: `a_new_row_that_cannot_be_read_is_reported_14528`.
pub async fn first_index_notice(framework_root: &Path, name: &str) -> Option<String> {
    let told = match spawn_for_new_row(framework_root, name) {
        Ok(running) => settled(running, CLIENT_WAIT).await?,
        Err(why) => format!("no search index was asked for: {why}"),
    };
    Some(format!("warning: project {name}: {told} (#14528)"))
}

/// The checkout to ensure, or `None` when there is nothing to send.
///
/// Test: `plan_is_empty_without_a_key_or_a_checkout`.
pub(crate) fn plan(project: &Project) -> Option<std::path::PathBuf> {
    project
        .project_key
        .as_deref()
        .filter(|k| !k.trim().is_empty())?;
    crate::project::local_checkout_for(project).filter(|p| p.is_dir())
}

#[cfg(test)]
#[path = "search_project_ensure_tests.rs"]
pub(crate) mod search_project_ensure_tests;
