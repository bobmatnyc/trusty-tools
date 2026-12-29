//! Managed-session target resolution for `pause`, `events`, `run` and
//! `activity` (#9834), and the combined project + managed resolution for
//! `info` (#9862) and `stop` (#14104).
//!
//! Why: those verbs resolved only project sessions or sent the raw argument,
//! so a managed session name read "not found" or reached the wrong route.
//! `session.rs` sits near the 500-SLOC cap, so the logic lives here.
//! What: [`resolve`] classifies a target against the managed list and fails
//! closed on a list error; [`project_only`] refuses a managed target for a
//! verb with no managed route; [`activity`] reads a managed session's activity
//! by canonical id; [`not_found`] is the shared 404 wording; [`info`]
//! resolves over both session lists at once.
//! Test: `target_tests.rs`.

use trusty_mpm::client::{
    DaemonClient, Liveness, ManagedSessionSummary, Resolvable, TargetMatch, classify_target,
    resolve_unique, shared_name_refusal, without_tombstones,
};

/// How a target classified against the managed session list.
enum Resolved {
    /// Exactly one managed session matched; carries its canonical id.
    Managed(String),
    /// Two or more managed sessions share the prefix; carries their names.
    Ambiguous(String),
    /// No managed session matched.
    Unmanaged,
}

/// A project-session verb that has no managed-session route.
#[derive(Clone, Copy)]
pub(crate) enum ProjectVerb {
    Pause,
    Events,
    Run,
}

impl ProjectVerb {
    /// The verb name and the managed alternative named in the refusal.
    fn words(self, id: &str) -> (&'static str, String) {
        match self {
            Self::Pause => (
                "pause",
                format!(
                    "`tm sessions stop {id}` (managed runtime-stop; undo with `tm sessions resume {id}`)"
                ),
            ),
            Self::Events => (
                "events",
                format!("`tm sessions activity {id}` or `tm sessions output {id}`"),
            ),
            Self::Run => ("run", format!("`tm sessions send {id} <text>`")),
        }
    }
}

/// The managed session list, read for `id_or_name`.
///
/// Why (#9834): a managed-list failure must never read as "not found" or fall
/// through to the project route.
/// What: a failure is the error
/// `could not list managed sessions to resolve '<x>': <cause>`.
/// Test: `*_list_error_never_reads_as_not_found_9834`.
async fn list(
    daemon: &DaemonClient,
    id_or_name: &str,
) -> anyhow::Result<Vec<ManagedSessionSummary>> {
    daemon.list_managed_sessions().await.map_err(|e| {
        anyhow::anyhow!("could not list managed sessions to resolve '{id_or_name}': {e}")
    })
}

/// The managed records a verb may act on for `id_or_name` (#14104).
///
/// Why: with `tm-api` decommissioned and `tm-api-2` live, `stop tm-api` must
/// not reach `tm-api-2` by its prefix.
/// What: the list [`without_tombstones`]. When only tombstones hold the exact
/// name, a project session of exactly that name is the target, so the result
/// is empty; without one it is an error, and the verb sends nothing.
/// Test: `stop_of_a_tombstones_name_takes_no_prefix_match_14104`,
/// `other_verbs_on_a_tombstones_name_take_no_prefix_match_14104`,
/// `an_exact_project_name_beats_a_managed_prefix_match_14104`.
pub(crate) async fn live_records(
    daemon: &DaemonClient,
    id_or_name: &str,
) -> anyhow::Result<Vec<ManagedSessionSummary>> {
    let all = list(daemon, id_or_name).await?;
    let held = all.iter().any(|m| m.resolve_name() == id_or_name);
    let left = without_tombstones(all, id_or_name);
    if held && left.is_empty() {
        let project = project_rows(daemon).await?;
        if !project.iter().any(|r| r.name == id_or_name) {
            anyhow::bail!(
                "session '{id_or_name}' not found: no live session has this name, only a decommissioned or deleted one"
            );
        }
    }
    Ok(left)
}

/// The managed id `stop` acts on, or `None` for the project route (#14104).
///
/// Why: a stopped managed record must not hide a live project session of the
/// same name; `stop` then reported success while that session kept running.
/// What: an exact id or a live managed holder of the exact name decides alone.
/// Otherwise the project list is read too, as `info` does: a project session
/// of exactly that name beats a managed prefix match, and a live one beside a
/// managed record that is not live goes through [`refuse_other_server`].
/// Test: `stop_of_a_stopped_record_goes_past_its_twin_on_one_server_14104`,
/// `stop_names_a_stopped_record_and_the_live_project_session_14104`,
/// `an_exact_project_name_beats_a_managed_prefix_match_14104`,
/// `stop_by_shared_name_reaches_the_one_stopped_record_14104`.
pub(crate) async fn stop_target(
    daemon: &DaemonClient,
    id_or_name: &str,
) -> anyhow::Result<Option<String>> {
    let managed = live_records(daemon, id_or_name).await?;
    let holders: Vec<_> = managed
        .iter()
        .filter(|m| m.resolve_name() == id_or_name)
        .collect();
    let settled = managed.iter().any(|m| m.id_matches(id_or_name))
        || holders.iter().any(|m| m.liveness() == Liveness::Live);
    if !settled {
        let mut project = project_rows(daemon).await?;
        project.retain(|r| r.name == id_or_name);
        if holders.is_empty() && !project.is_empty() {
            return Ok(None);
        }
        project.retain(|r| r.liveness == Liveness::Live);
        if !project.is_empty() {
            let managed = managed_rows(daemon, id_or_name).await?;
            refuse_other_server(&managed, &project, id_or_name)?;
        }
    }
    resolve_unique(&managed, id_or_name)
        .map(|found| found.map(|m| m.id.clone()))
        .map_err(anyhow::Error::msg)
}

/// `Err` unless the live `project` rows of a name are on the tmux server of the
/// managed records of that name that are not live (#14104).
///
/// Why: at its start the daemon registers a managed session's pane as a project
/// row too. After claude exits, that row still reads Active, but on one server
/// the two are one tmux session, and the managed stop ends it.
/// What: compares `tmux_socket`; a project row without it is on the default
/// server. A managed row without it comes from an older daemon: its server is
/// unknown, and a guess could leave the live session running, so that is an
/// error too. The text advises the project id only when every managed record is
/// stored as stopped, because the project delete may decommission another one
/// on its own server (#14627).
/// Test: `stop_of_a_stopped_record_goes_past_its_twin_on_one_server_14104`,
/// `stop_refuses_a_live_project_session_on_another_or_unknown_server_14104`,
/// `stop_advises_an_id_only_when_no_record_can_be_lost_14104`.
fn refuse_other_server(managed: &[Row], project: &[Row], name: &str) -> anyhow::Result<()> {
    fn socket(row: &Row) -> Option<&str> {
        row.raw.get("tmux_socket").and_then(|v| v.as_str())
    }
    let holders: Vec<&Row> = managed
        .iter()
        .filter(|r| r.name == name && r.liveness != Liveness::Terminal)
        .collect();
    let known = holders.iter().all(|r| r.raw.get("tmux_socket").is_some());
    let one_server = holders
        .iter()
        .all(|h| project.iter().all(|p| socket(h) == socket(p)));
    if known && one_server {
        return Ok(());
    }
    let why = if known {
        "they are on different tmux servers"
    } else {
        "the daemon does not say on which tmux server the managed session is"
    };
    let dead: Vec<&str> = holders.iter().map(|r| r.id.as_str()).collect();
    let live: Vec<&str> = project.iter().map(|r| r.id.as_str()).collect();
    let all_stored_stopped = holders
        .iter()
        .all(|r| r.raw.get("persisted_state").and_then(|v| v.as_str()) == Some("stopped"));
    let advice = if all_stored_stopped {
        format!("; to stop the live one, use its id {}", live.join(" or "))
    } else {
        String::new()
    };
    anyhow::bail!(
        "session name '{name}' is ambiguous: managed session {} is not live, project session {} is; {why}; nothing was done{advice}",
        dead.join(", "),
        live.join(", ")
    )
}

/// Classify `id_or_name` against `managed` by the shared precedence.
///
/// What: id-exact, name-exact, unique name-prefix. #14104: a name that several
/// live sessions share is an error listing their full ids.
/// Test: `every_verb_refuses_two_live_sessions_of_one_name_14104`.
fn resolve(managed: &[ManagedSessionSummary], id_or_name: &str) -> anyhow::Result<Resolved> {
    Ok(match classify_target(managed, id_or_name) {
        TargetMatch::Found(m) => Resolved::Managed(m.id.clone()),
        TargetMatch::Ambiguous(all) => {
            if let Some(why) = shared_name_refusal(&all, id_or_name) {
                anyhow::bail!("{why}"); // #14104
            }
            let names: Vec<&str> = all.iter().map(|m| m.name.as_str()).collect();
            Resolved::Ambiguous(names.join(", "))
        }
        TargetMatch::NotFound => Resolved::Unmanaged,
    })
}

/// Gate a project-only verb: refuse a managed target before any request.
///
/// Why (#9834): managed sessions have no pause, events or command route, so
/// sending the project request reads as "not found" or acts on a project
/// session of the same name. A managed match wins a name clash, as for Stop
/// and Resume.
/// What: `Err` naming the alternative for a managed match, or the [`list`]
/// error; `Ok(Some(names))` for an ambiguous managed prefix (the caller
/// still tries the project route, where an exact project name wins);
/// `Ok(None)` when nothing managed matched.
/// Test: `*_on_managed_name_is_refused*_9834`,
/// `ambiguous_managed_prefix_with_project_404_is_ambiguity_9834`.
pub(crate) async fn project_only(
    daemon: &DaemonClient,
    id_or_name: &str,
    verb: ProjectVerb,
) -> anyhow::Result<Option<String>> {
    // #14104: a tombstone must not hide a live project session of that name.
    let managed = live_records(daemon, id_or_name).await?;
    match resolve(&managed, id_or_name)? {
        Resolved::Managed(id) => {
            let (name, alternative) = verb.words(&id);
            anyhow::bail!(
                "session '{id_or_name}' is a managed session; {name} is not supported for managed sessions; use {alternative}"
            )
        }
        Resolved::Ambiguous(names) => Ok(Some(names)),
        Resolved::Unmanaged => Ok(None),
    }
}

/// The error for a target the project route did not find: the managed
/// ambiguity when there was one, else "not found".
pub(crate) fn not_found(id_or_name: &str, ambiguous: Option<String>) -> anyhow::Error {
    match ambiguous {
        Some(names) => anyhow::anyhow!(
            "session '{id_or_name}' is ambiguous: it matches {names}; use a full name or id"
        ),
        None => anyhow::anyhow!("session '{id_or_name}' not found"),
    }
}

/// `tm sessions activity <id|name|prefix>`.
///
/// Why (#9834): the raw argument went straight into the activity path, so a
/// managed session name or prefix read "not found".
/// What: a managed match reads `/api/v1/sessions/managed/{id}/activity` by
/// canonical id; an ambiguous prefix is an error naming the candidates and
/// sends nothing; no match passes the raw argument through, so the daemon
/// answers its own 404.
/// Test: `activity_*_9834`.
pub(crate) async fn activity(daemon: &DaemonClient, id_or_name: String) -> anyhow::Result<()> {
    let id = match resolve(&list(daemon, &id_or_name).await?, &id_or_name)? {
        Resolved::Managed(id) => id,
        Resolved::Ambiguous(names) => return Err(not_found(&id_or_name, Some(names))),
        Resolved::Unmanaged => id_or_name,
    };
    crate::commands::managed::session_activity(daemon, id).await
}

/// A `{ "sessions": [...] }` list body, kept as raw JSON rows.
#[derive(serde::Deserialize)]
struct ListBody {
    sessions: Vec<serde_json::Value>,
}

/// One session row `info` resolves over (#9862): its id, its name, and the
/// raw JSON printed on a match, so unknown fields survive.
struct Row {
    id: String,
    name: String,
    /// #14104: decides between rows of one name.
    liveness: Liveness,
    /// A project row; it wins an exact tie of equal liveness.
    project: bool,
    raw: serde_json::Value,
}

impl Resolvable for Row {
    fn id_matches(&self, query: &str) -> bool {
        self.id == query
    }
    fn resolve_name(&self) -> &str {
        &self.name
    }
    fn resolve_id(&self) -> String {
        self.id.clone()
    }
    fn liveness(&self) -> Liveness {
        self.liveness
    }
    fn wins_tie(&self) -> bool {
        self.project
    }
}

/// The [`Liveness`] of a raw row, by its store's own state words (#14104).
fn liveness_of(raw: &serde_json::Value, project: bool) -> Liveness {
    let word = |key: &str| raw.get(key).and_then(|v| v.as_str());
    match (project, word("status")) {
        (true, Some("Stopped")) => Liveness::Dormant,
        (true, _) => Liveness::Live,
        (false, _) => {
            Liveness::of_managed(word("state").unwrap_or_default(), word("persisted_state"))
        }
    }
}

/// Key each raw row by its string `id` and its store's name field.
fn rows(list: ListBody, project: bool) -> Vec<Row> {
    let name_key = if project { "tmux_name" } else { "name" };
    let text = |raw: &serde_json::Value, key: &str| {
        raw.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    list.sessions
        .into_iter()
        .map(|raw| Row {
            id: text(&raw, "id"),
            name: text(&raw, name_key),
            liveness: liveness_of(&raw, project),
            project,
            raw,
        })
        .collect()
}

/// The project session list; a failure is an error, as before #9862.
async fn project_rows(daemon: &DaemonClient) -> anyhow::Result<Vec<Row>> {
    let list: ListBody = daemon
        .get("/sessions")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(rows(list, true))
}

/// The managed session list; every failure is the list error (#9862).
async fn managed_rows(daemon: &DaemonClient, id_or_name: &str) -> anyhow::Result<Vec<Row>> {
    let fail = |cause: &dyn std::fmt::Display| {
        anyhow::anyhow!("could not list managed sessions to resolve '{id_or_name}': {cause}")
    };
    let resp = daemon
        .get("/api/v1/sessions/managed")
        .send()
        .await
        .map_err(|e| fail(&e))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(fail(
            &"the daemon has no managed-session route (HTTP 404); it is older than this CLI, so update and restart it",
        ));
    }
    let list: ListBody = resp
        .error_for_status()
        .map_err(|e| fail(&e))?
        .json()
        .await
        .map_err(|e| fail(&e))?;
    Ok(rows(list, false))
}

/// `tm sessions info <id|name|prefix>`: the raw JSON of the one matching
/// project or managed session.
///
/// Why (#9862): `info` matched only an exact id or name, read the project id
/// at a field the bare-string UUID never has, and turned every managed-list
/// failure into "not found".
/// What: fetches both lists, then runs ONE [`classify_target`] over the
/// project rows followed by the managed rows: id-exact, name-exact, unique
/// name-prefix, with a project row winning an exact tie of equal liveness and
/// the live row winning over a stopped one or a tombstone (#14104). A prefix matching
/// two or more rows in either store is an error naming them. A project-list
/// failure is the HTTP error; a managed-list failure, 404 included, is
/// `could not list managed sessions to resolve '<x>': <cause>`.
/// Test: `info_*_9862` in `target_tests.rs`.
pub(crate) async fn info(
    daemon: &DaemonClient,
    id_or_name: &str,
) -> anyhow::Result<serde_json::Value> {
    let (project, managed) = tokio::join!(project_rows(daemon), managed_rows(daemon, id_or_name));
    let mut all = project?;
    all.extend(managed?);
    match classify_target(&all, id_or_name) {
        TargetMatch::Found(row) => Ok(row.raw.clone()),
        TargetMatch::Ambiguous(rows) => {
            if let Some(why) = shared_name_refusal(&rows, id_or_name) {
                anyhow::bail!("{why}"); // #14104
            }
            let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
            Err(not_found(id_or_name, Some(names.join(", "))))
        }
        TargetMatch::NotFound => Err(not_found(id_or_name, None)),
    }
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod target_tests;
