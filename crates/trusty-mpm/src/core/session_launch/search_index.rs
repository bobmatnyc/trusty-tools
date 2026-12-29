//! The trusty-search step of a session start: open the project's index (#14528).
//!
//! Why: a session start used to find-or-create the index and reindex it when it
//! was over an hour old, so every launch could start a full rebuild. The owner's
//! rule: the first index is built at registration, and a session start only
//! loads what exists.
//! What: [`open_session_index`] asks the daemon to load the index at the
//! session's own project root through
//! [`trusty_common::search_index::open_project_index`], and returns the id for
//! `TRUSTY_INDEX` ([`crate::core::mcp_session_env`], #4181). No path from here
//! creates, rebuilds, reindexes or unparks an index, or names another
//! project's index.
//! Test: `tests_search_index.rs`.

use std::path::{Path, PathBuf};

use trusty_common::search_index::{ProjectIndexReport, open_project_index};

/// Load the index of the session's project and return its id.
///
/// Why: `TRUSTY_INDEX` must name an index the daemon has (#1373, #5091); a
/// wrong id answers every search in the session with 404.
/// What: [`open_session_index_reporting`]'s id, `None` when there is no index
/// at the project root. The session still starts, unpinned.
/// Test: `a_session_start_with_no_daemon_pins_nothing_and_says_so`.
pub(crate) fn open_session_index(project_root: &Path) -> Option<String> {
    open_session_index_reporting(project_root).id
}

/// What a launch learned about its project's index (#14185).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct LaunchIndex {
    /// The id to pin, or `None` when the daemon named none.
    pub(super) id: Option<String>,
    /// The launch notice when the index is missing, empty, stale or not usable.
    pub(super) problem: Option<String>,
    /// What to say without a warning while the word search loads (#14528).
    pub(super) notice: Option<String>,
}

/// [`open_session_index`], keeping why the index is not ready (#14185).
///
/// What: a directory with no project ([`session_index_root`]) sends nothing.
/// Any other start sends one open; every state but a ready index, or one that
/// loads at the first search, is the `problem`, and nothing is sent to repair
/// it (#14528).
/// Test: `a_session_start_only_opens_its_own_index`,
/// `a_directory_with_no_project_sends_nothing`,
/// `concurrent_session_starts_send_only_opens`,
/// `an_older_daemon_is_only_read_at_session_start`.
pub(super) fn open_session_index_reporting(project_root: &Path) -> LaunchIndex {
    let registry_dir = crate::project::registry_data_dir();
    let Some(root) = session_index_root(project_root, &registry_dir) else {
        tracing::info!(
            "{} belongs to no project: no search index opened (#14528)",
            project_root.display()
        );
        return LaunchIndex::default();
    };
    launch_outcome(&open_project_index(&root))
}

/// The root whose index a session in `project_root` owns, or `None`.
///
/// Why: a session outside any project must not fall back to some other index.
/// What: the git root of `project_root`, else `project_root` itself when it is
/// a registered project's checkout. The home directory and `/` are never one.
/// Test: `a_directory_with_no_project_sends_nothing`.
pub(super) fn session_index_root(project_root: &Path, registry_dir: &Path) -> Option<PathBuf> {
    let root = trusty_common::resolve_project_root(project_root);
    if trusty_common::refuse_unindexable_root(&root).is_some() {
        return None;
    }
    let known = root.join(".git").exists() || registered_project_for(&root, registry_dir).is_some();
    known.then_some(root)
}

/// The root whose index a session in `dir` is pinned to, or `None` when its
/// manifest turns trusty-search off or `dir` belongs to no project.
///
/// Why: the daemon reports on the same index the launch opens (#14528), so both
/// must pass the same two gates.
/// What: the `[mcp] trusty_search` toggle, then [`session_index_root`].
/// Test: `a_spawn_answers_the_problem_of_its_own_index_14528`.
pub(crate) fn session_search_root(dir: &Path) -> Option<PathBuf> {
    let fw = crate::core::paths::FrameworkPaths::for_managed_workspace(dir);
    let (_, search) = crate::core::mcp_session_env::resolve_conditional_mcp_toggles(&fw, dir);
    if !search {
        return None;
    }
    session_index_root(dir, &crate::project::registry_data_dir())
}

/// The launch outcome of one open, logging a problem.
fn launch_outcome(report: &ProjectIndexReport) -> LaunchIndex {
    let problem = report.problem();
    if let Some(text) = &problem {
        tracing::warn!("session start: {text}; no reindex was requested (#14528)");
    }
    let notice = report.notice();
    if let Some(text) = &notice {
        tracing::info!("session start: {text} (#14528)");
    }
    LaunchIndex {
        id: report.index_id.clone(),
        problem,
        notice,
    }
}

/// The registry project whose checkout is `project_root`'s project root (#10530).
///
/// Why: registration and the published active set must derive from the same
/// stored key; both resolve the root first, so this does too.
/// What: [`crate::project::registered_project_for_root_in`] over
/// [`trusty_common::resolve_project_root`]; `None` for an unregistered root.
/// Test: `index_id_matches_between_registration_publication_and_trusty_code` in
/// `project/project_key_tests.rs`.
pub(crate) fn registered_project_for(
    project_root: &Path,
    registry_dir: &Path,
) -> Option<trusty_common::RegisteredProject> {
    let root = trusty_common::resolve_project_root(project_root);
    crate::project::registered_project_for_root_in(registry_dir, &root)
}
