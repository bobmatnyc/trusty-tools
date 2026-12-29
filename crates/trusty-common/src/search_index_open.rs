//! Load a project's trusty-search index and report its state, changing nothing
//! (#14528).
//!
//! Why: a session start called the find-or-create path, so an index last
//! indexed over an hour ago, an empty one or a missing one started a full
//! reindex. The owner's rule is that a session start only opens an index.
//! What: [`open_project_index_at`] sends `search.project.open` for one root and
//! turns the answer into a [`ProjectIndexReport`]. A daemon that predates the
//! method is only read (`search.indexes.list`, then `search.index.status`).
//! No path here sends a create, a reindex or an unpark.
//! Test: `search_index_open_tests.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::reconcile::index_id_serving_root;
use crate::search_rpc::{
    self, METHOD_INDEX_STATUS, METHOD_INDEXES_LIST, METHOD_PROJECT_OPEN, SearchRpcError, call_at,
};
use crate::uds::server::CODE_METHOD_NOT_FOUND;

/// Bound of one open: a cold load reads the whole stored index.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// Bound of each read of an older daemon.
const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Age past which an index nothing refreshed is reported as stale.
///
/// An index younger than this is only logged with its age: the first search
/// starts the watcher, whose check finds missed edits.
const STALE_AFTER_HOURS: i64 = 24;

/// What a load-only open found (#14528).
///
/// Why: Fail-Open Check — each failure has its own value, so none can read as
/// an open index.
/// Test: `each_index_state_is_reported_and_nothing_is_queued`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProjectIndexState {
    /// Loaded, holding chunks, indexed within the last day.
    Ready,
    /// The daemon has no index at this root.
    NotIndexed,
    /// A daemon older than the open call lists no index at this root; it may be
    /// missing or parked.
    NotListed,
    /// A daemon older than the open call has the index at this root, but not in
    /// memory; it loads at the first search.
    NotLoaded,
    /// Parked for a reason a session start does not undo, and left parked; the
    /// text is the daemon's park reason.
    Parked(String),
    /// Loaded, but its word search is still being opened or rebuilt; the other
    /// search lanes answer meanwhile.
    WordsLoading,
    /// Loaded, but it holds nothing; the text says why when it is known.
    Empty(String),
    /// Loaded and usable, but not known to be current; the text says why.
    Stale(String),
    /// Not usable now, or its state could not be read; the text says why.
    Unavailable(String),
    /// Nothing was sent: this is a test process (#4255).
    SkippedUnderTest,
}

/// The state of the index at one project root (#14528).
///
/// What: `index_id` is set only when the daemon named the index it has at
/// `root`, so it is safe to pin. `opened` is true only when the daemon loaded
/// it for this call; an older daemon's index is only read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProjectIndexReport {
    /// The project root the question was asked for.
    pub root: PathBuf,
    /// The index the daemon has at that root.
    pub index_id: Option<String>,
    /// Whether this call left the index loaded and unparked.
    pub opened: bool,
    /// What the daemon said about it.
    pub state: ProjectIndexState,
}

impl ProjectIndexReport {
    fn new(root: &Path, index_id: Option<String>, state: ProjectIndexState) -> Self {
        Self {
            root: root.to_path_buf(),
            index_id,
            opened: false,
            state,
        }
    }

    fn unavailable(root: &Path, index_id: Option<String>, why: String) -> Self {
        Self::new(root, index_id, ProjectIndexState::Unavailable(why))
    }

    /// The text to warn with; `None` when the index is ready, when it or its
    /// word search is loading by itself, or when nothing was asked.
    ///
    /// What: names the root or index, the state with its reason, and the
    /// explicit command that builds or refreshes it. It promises no repair.
    /// Test: `each_index_state_is_reported_and_nothing_is_queued`.
    #[must_use]
    pub fn problem(&self) -> Option<String> {
        let root = self.root.display();
        let fix = format!("run `trusty-search index {root}`");
        let index = match &self.index_id {
            Some(id) => format!("search index {id}"),
            None => format!("the search index of {root}"),
        };
        Some(match &self.state {
            ProjectIndexState::Ready
            | ProjectIndexState::NotLoaded
            | ProjectIndexState::WordsLoading
            | ProjectIndexState::SkippedUnderTest => return None,
            ProjectIndexState::NotIndexed => {
                format!("{root} has no search index; {fix} to build it")
            }
            ProjectIndexState::NotListed => format!(
                "trusty-search lists no index for {root} (missing or parked); update \
                 trusty-search, or {fix}"
            ),
            ProjectIndexState::Parked(reason) => {
                let id = self.index_id.as_deref().unwrap_or("<index_id>");
                format!(
                    "{index} is parked ({reason}) and stays parked, so this session has no \
                     search index; run `trusty-search project unpark {id}` to use it again"
                )
            }
            ProjectIndexState::Empty(why) => {
                format!("{index} is empty{why}; {fix} if it stays empty")
            }
            ProjectIndexState::Stale(why) => {
                format!("{index} may be stale: {why}; {fix} to refresh it")
            }
            ProjectIndexState::Unavailable(why) => format!("{index} is unavailable: {why}"),
        })
    }

    /// The text to say, without a warning, while the word search loads.
    ///
    /// Test: `a_loading_word_search_is_told_and_a_fault_is_warned_14528`.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        if self.state != ProjectIndexState::WordsLoading {
            return None;
        }
        let index = match &self.index_id {
            Some(id) => format!("search index {id}"),
            None => format!("the search index of {}", self.root.display()),
        };
        Some(format!(
            "{index}: word search is still loading; until then a search has no word matches"
        ))
    }
}

/// [`open_project_index_at`] on the running daemon's socket, for a synchronous
/// caller (#14528).
///
/// What: a test process sends nothing ([`ProjectIndexState::SkippedUnderTest`]);
/// a missing socket is [`ProjectIndexState::Unavailable`].
/// Test: `an_open_sends_nothing_from_a_test_process`.
#[must_use]
pub fn open_project_index(root: &Path) -> ProjectIndexReport {
    if crate::running_under_test_harness() {
        return ProjectIndexReport::new(root, None, ProjectIndexState::SkippedUnderTest);
    }
    match search_rpc::search_socket() {
        Ok(socket) if socket.exists() => open_blocking(&socket, root),
        Ok(_) => ProjectIndexReport::unavailable(root, None, "trusty-search is not running".into()),
        Err(e) => ProjectIndexReport::unavailable(
            root,
            None,
            format!("the trusty-search socket is unknown ({e:#})"),
        ),
    }
}

/// [`open_project_index_at`] on its own thread and runtime, so a caller that is
/// itself inside a runtime can block on it (as `search_rpc::call_blocking`).
fn open_blocking(socket: &Path, root: &Path) -> ProjectIndexReport {
    let (at, asked) = (socket.to_path_buf(), root.to_path_buf());
    let worker = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map(|runtime| runtime.block_on(open_project_index_at(&at, &asked)))
    });
    let why = match worker.join() {
        Ok(Ok(report)) => return report,
        Ok(Err(e)) => format!("no runtime for the call ({e})"),
        Err(_) => "the call panicked".to_string(),
    };
    ProjectIndexReport::unavailable(root, None, why)
}

/// Load the index at `root` through `socket` and report its state (#14528).
///
/// Why: see the module doc.
/// What: one `search.project.open`. Its refusals map to `NotIndexed`, `Parked`
/// or `Unavailable`; an answer for another root, or without an index id, is
/// `Unavailable` with no id. A daemon that does not know the method is read
/// only, see [`read_older_daemon`].
/// Test: `each_index_state_is_reported_and_nothing_is_queued`,
/// `an_older_daemon_is_only_read`, `an_answer_for_another_root_is_not_pinned`.
pub async fn open_project_index_at(socket: &Path, root: &Path) -> ProjectIndexReport {
    let params = serde_json::json!({ "root": root.to_string_lossy() });
    let body = match call_at(socket, METHOD_PROJECT_OPEN, params, OPEN_TIMEOUT).await {
        Ok(body) => body,
        Err(e) => return refused(socket, root, &e).await,
    };
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let Some(id) = text("index_id") else {
        let why = "it answered without an index id".to_string();
        return ProjectIndexReport::unavailable(root, None, why);
    };
    if !text("root_path").is_some_and(|r| crate::identifies_same_path(Path::new(r), root)) {
        let why = format!("the daemon answered with index {id}, which has another root");
        return ProjectIndexReport::unavailable(root, None, why);
    }
    let state = match body.get("status") {
        Some(status) => classify(status),
        None => ProjectIndexState::Unavailable(format!(
            "its status could not be read ({})",
            body.get("status_error").unwrap_or(&Value::Null)
        )),
    };
    let mut report = ProjectIndexReport::new(root, Some(id.to_string()), state);
    report.opened = true;
    report
}

/// The report for an open the daemon did not answer with a result.
async fn refused(socket: &Path, root: &Path, error: &anyhow::Error) -> ProjectIndexReport {
    let Some(rpc) = error.downcast_ref::<SearchRpcError>() else {
        return ProjectIndexReport::unavailable(root, None, format!("no answer ({error:#})"));
    };
    if rpc.code == CODE_METHOD_NOT_FOUND {
        return read_older_daemon(socket, root).await;
    }
    let data = |key: &str| {
        let value = rpc.data.as_ref().and_then(|d| d.get(key));
        value.and_then(Value::as_str)
    };
    if data("error") == Some("project_not_indexed") {
        return ProjectIndexReport::new(root, None, ProjectIndexState::NotIndexed);
    }
    // The daemon names an index it has at this root but did not load.
    let id = data("index_id").map(str::to_string);
    if data("error") == Some("index_parked") {
        let reason = data("reason").unwrap_or("unknown").to_string();
        return ProjectIndexReport::new(root, id, ProjectIndexState::Parked(reason));
    }
    ProjectIndexReport::unavailable(root, id, rpc.message.clone())
}

/// The state a daemon without `search.project.open` can tell (#14528).
///
/// Why: asking an older daemon to load or unpark an index queues a reindex, so
/// it is only read.
/// What: finds the id by root in `search.indexes.list`, then reads
/// `search.index.status`. A failed read is `Unavailable`. The same list names
/// the parked indexes with their reason, so a park an operator asked for is
/// `Parked` here too; a decommission park stays `NotListed`. An index that is
/// only unloaded is `NotLoaded` with its id, and its status is not asked.
/// Test: `an_older_daemon_is_only_read`,
/// `an_older_daemon_names_the_unloaded_index_of_this_root_14528`,
/// `an_older_daemon_reports_an_operator_park`.
async fn read_older_daemon(socket: &Path, root: &Path) -> ProjectIndexReport {
    let params = serde_json::json!({ "details": true });
    let list = match call_at(socket, METHOD_INDEXES_LIST, params, READ_TIMEOUT).await {
        Ok(list) => list,
        Err(e) => {
            let why = format!("the index list could not be read ({e:#})");
            return ProjectIndexReport::unavailable(root, None, why);
        }
    };
    let Some(id) = index_id_serving_root(&list, root) else {
        if let Some(id) = unloaded_index_at(&list, root) {
            tracing::info!("search index {id} is registered and loads at the first search");
            return ProjectIndexReport::new(root, Some(id), ProjectIndexState::NotLoaded);
        }
        if let Some((id, reason)) = kept_park_at(&list, root) {
            return ProjectIndexReport::new(root, Some(id), ProjectIndexState::Parked(reason));
        }
        return ProjectIndexReport::new(root, None, ProjectIndexState::NotListed);
    };
    let params = serde_json::json!({ "index_id": id });
    let state = match call_at(socket, METHOD_INDEX_STATUS, params, READ_TIMEOUT).await {
        Ok(status) => classify(&status),
        Err(e) => ProjectIndexState::Unavailable(format!("its status could not be read ({e:#})")),
    };
    ProjectIndexReport::new(root, Some(id), state)
}

/// The id of the index at `root` that is registered but not loaded, from a
/// `search.indexes.list` body (#14528).
///
/// Why: such an index is missing from `indexes`, so it read as no index at all.
/// What: it is the `parked` row `{id, root_path, root_state}` at `root` itself.
/// A park adds `parked` and `reason`, so a row with either key is not one.
/// Fail-Open Check: a row with a missing or malformed field, or whose root the
/// daemon does not call `present`, is not one either.
/// Test: `an_older_daemon_names_the_unloaded_index_of_this_root_14528`.
#[must_use]
pub fn unloaded_index_at(list: &Value, root: &Path) -> Option<String> {
    let rows = list.get("parked").and_then(Value::as_array)?;
    rows.iter().find_map(|row| {
        let text = |key: &str| row.get(key).and_then(Value::as_str);
        let id = text("id").filter(|id| !id.is_empty())?;
        let unloaded = row.get("parked").is_none()
            && row.get("reason").is_none()
            && text("root_state") == Some("present")
            && crate::identifies_same_path(Path::new(text("root_path")?), root);
        unloaded.then(|| id.to_string())
    })
}

/// The id and reason of a park at `root` that a session start leaves alone, from
/// a `search.indexes.list` body (#14528).
///
/// What: a `parked` row with no reason is only unloaded, and `decommissioned` is
/// the one reason tm writes by itself; neither counts.
/// Test: `an_older_daemon_reports_an_operator_park`.
fn kept_park_at(list: &Value, root: &Path) -> Option<(String, String)> {
    let rows = list.get("parked").and_then(Value::as_array)?;
    rows.iter().find_map(|row| {
        let text = |key: &str| row.get(key).and_then(Value::as_str);
        let reason = text("reason").filter(|r| *r != "decommissioned")?;
        if !crate::identifies_same_path(Path::new(text("root_path")?), root) {
            return None;
        }
        Some((text("id")?.to_string(), reason.to_string()))
    })
}

/// Whether the word search of a loaded index can answer (#14194, #14528).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WordSearch {
    /// It answers; an engine that names no state is in memory.
    Ready,
    /// Its files are being opened or rebuilt.
    Loading,
    /// Neither: it failed, was given up, or has no readable state.
    Fault(String),
}

/// The [`WordSearch`] of one `search.index.status` body.
///
/// Test: `a_loading_word_search_is_told_and_a_fault_is_warned_14528`.
#[must_use]
pub fn word_search(status: &Value) -> WordSearch {
    let field = |key: &str| status.get(key).filter(|v| !v.is_null());
    let engine = field("lexical_engine");
    match field("lexical_state").map(Value::as_str) {
        None if engine.is_none_or(|engine| engine == "memory") => WordSearch::Ready,
        Some(Some("ready")) => WordSearch::Ready,
        Some(Some("opening" | "rebuilding")) => WordSearch::Loading,
        state => WordSearch::Fault(state.flatten().unwrap_or("state unknown").to_string()),
    }
}

/// The state one `search.index.status` body describes (#14528).
///
/// Why: Fail-Open Check — a field that is missing or malformed is a reported
/// state, never `Ready`. An index whose word search cannot answer is not
/// `Ready` either: a fault is `Unavailable`, a load in progress is
/// `WordsLoading` unless something else is wrong too.
/// Test: `each_index_state_is_reported_and_nothing_is_queued`,
/// `a_loading_word_search_is_told_and_a_fault_is_warned_14528`.
fn classify(status: &Value) -> ProjectIndexState {
    let field = |key: &str| status.get(key).filter(|v| !v.is_null());
    if let Some(failure) = field("corpus_open_failure") {
        return ProjectIndexState::Unavailable(format!(
            "its stored data could not be opened ({failure})"
        ));
    }
    let Some(chunks) = field("chunk_count").and_then(Value::as_u64) else {
        return ProjectIndexState::Unavailable("its chunk count could not be read".to_string());
    };
    let daemon_state = field("status").and_then(Value::as_str).unwrap_or("unknown");
    let building = daemon_state == "indexing";
    if chunks == 0 {
        let why = if building {
            " (a build is running)"
        } else {
            ""
        };
        return ProjectIndexState::Empty(why.to_string());
    }
    // #14528: the daemon can answer while the word files of #14194 are still
    // opened or rebuilt on their own thread.
    let words = word_search(status);
    if let WordSearch::Fault(state) = &words {
        return ProjectIndexState::Unavailable(format!(
            "its word search is not available (word index {state}); a search has no word matches"
        ));
    }
    if !building && daemon_state != "ready" {
        let cause = field("degraded_reason").or(field("last_walk_error"));
        let cause = cause.map(|c| format!(" ({c})")).unwrap_or_default();
        return ProjectIndexState::Stale(format!("the daemon reports it {daemon_state}{cause}"));
    }
    let indexed_at = field("last_indexed")
        .and_then(Value::as_str)
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    let Some(indexed_at) = indexed_at else {
        return ProjectIndexState::Stale("its last-indexed time could not be read".to_string());
    };
    let hours = chrono::Utc::now()
        .signed_duration_since(indexed_at.with_timezone(&chrono::Utc))
        .num_hours();
    if hours >= STALE_AFTER_HOURS {
        return ProjectIndexState::Stale(format!("last indexed {hours} hours ago"));
    }
    if words == WordSearch::Loading {
        return ProjectIndexState::WordsLoading;
    }
    tracing::debug!("search index opened, last indexed {hours} hours ago; no reindex queued");
    ProjectIndexState::Ready
}

#[cfg(test)]
#[path = "search_index_open_tests.rs"]
mod tests;
