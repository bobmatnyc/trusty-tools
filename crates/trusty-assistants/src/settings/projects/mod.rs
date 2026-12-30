//! `ta settings projects list|get|set`: the owner-made project list (#14069).
//!
//! Why: the owner ruled that a project is only what the owner creates and
//! curates ("I want to be configure them manually"). The registry
//! `~/.trusty-agents/projects.json` (`crate::registry`) is filled by
//! discovery, keyed by path, and read by the chat server and the knowledge
//! pipeline, so the owner list lives in its own file and reads nothing from
//! that registry: no discovered entry is ever imported.
//! What: one JSON file, [`owner_projects_path`], holds every [`Project`].
//! [`list_at`] and [`get_at`] read it; [`set_at`] applies one [`Action`]
//! under one file lock, comparing the revision first. The revision is the
//! SHA-256 of the file text; every project a verb prints carries it. Each
//! write stores a fresh random `write_id`, so no two writes give one text
//! and a revision is never issued twice (#14120). There is no delete.
//! Test: `tests` — the whole module.

pub mod actions;
pub mod roots;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use actions::{Action, Change};

use super::cli::{Flags, no_more, required};
use super::{SettingsError, read_optional, revision_of};

/// The owner list's file name, under the TA data dir (`~/.trusty-agents`).
pub const OWNER_PROJECTS_FILE: &str = "owner-projects.json";

/// The `ta settings --help` lines of the `projects` family.
pub const USAGE: &str = concat!(
    "\nOwner-made projects (#14069):\n  ",
    env!("TA_BIN_NAME"),
    " settings projects list\n  ",
    env!("TA_BIN_NAME"),
    " settings projects get --id <id>\n  ",
    env!("TA_BIN_NAME"),
    " settings projects set --action create --title <t> [--roots <JSON array>]\n  ",
    env!("TA_BIN_NAME"),
    " settings projects set --action rename|hide|show|add-root|remove-root|link|unlink\n      \
--id <id> --revision <rev> [--title <t>|--path <abs dir>|--assistant <id>]\n",
);

/// One owner-made project as the file stores it.
///
/// Why: the owner names a project by its `id`, which never changes; the
/// title, the roots and the linked assistants are all editable.
/// What: `id` is `prj_` and a random v4 UUID ([`actions::new_id`]), never
/// derived from a title or a path. `roots` are canonical absolute
/// directories; `assistants` are instance ids, the only grant of project
/// access. The revision is the file's, so it is not stored here.
/// Test: `tests::create_returns_a_random_id_and_the_full_project`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub roots: Vec<String>,
    #[serde(default)]
    pub assistants: Vec<String>,
    #[serde(serialize_with = "whole_seconds")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "whole_seconds")]
    pub updated_at: DateTime<Utc>,
}

/// `t` as RFC 3339 UTC at whole seconds, `YYYY-MM-DDTHH:MM:SSZ`.
///
/// Why: #14069 — Swift's default `.iso8601` date decoder refuses a
/// fractional second, which chrono's default form carries.
/// Test: `tests::timestamps_are_whole_seconds_utc`.
pub fn stamp(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Serialize a timestamp as [`stamp`] does.
fn whole_seconds<S: serde::Serializer>(t: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&stamp(t))
}

impl Project {
    /// `{id, title, hidden, roots, assistants, revision, created_at,
    /// updated_at}`, with the file's `revision`.
    pub fn view(&self, revision: &str) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "hidden": self.hidden,
            "roots": self.roots,
            "assistants": self.assistants,
            "revision": revision,
            "created_at": stamp(&self.created_at),
            "updated_at": stamp(&self.updated_at),
        })
    }
}

/// The whole owner file: `{"projects": [...], "write_id": "<uuid>"}`.
///
/// What: `write_id` is replaced by a random v4 UUID on every write and never
/// printed. A file without one (written before #14120) reads as empty.
/// Test: `tests::a_list_without_the_new_field_loads_and_is_checked`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct OwnerFile {
    #[serde(default)]
    pub projects: Vec<Project>,
    // #14120: random, not a counter: an older `ta` drops this field when it
    // rewrites the file, and a counter would then restart.
    #[serde(default)]
    write_id: String,
}

/// `<home>/.trusty-agents/owner-projects.json`.
/// Test: `tests::the_owner_file_is_not_the_discovered_registry`.
pub fn owner_projects_path_under(home: &Path) -> PathBuf {
    crate::assistants::app_dir(home).join(OWNER_PROJECTS_FILE)
}

/// [`owner_projects_path_under`] the user's home directory.
///
/// # Errors
///
/// [`SettingsError::Failed`] when no home directory resolves.
pub fn owner_projects_path() -> Result<PathBuf, SettingsError> {
    let home = dirs::home_dir()
        .ok_or_else(|| SettingsError::Failed("no home directory resolves".into()))?;
    Ok(owner_projects_path_under(&home))
}

/// The refusal for an id the list does not hold.
pub(crate) fn unknown(id: &str) -> SettingsError {
    SettingsError::NotFound(format!("there is no project `{id}`"))
}

/// Parse the owner file's text; a malformed file is a failure, never empty.
fn parse(raw: &str) -> Result<OwnerFile, SettingsError> {
    serde_json::from_str(raw).map_err(|e| {
        SettingsError::Failed(format!(
            "the owner project list does not parse (line {}, column {})",
            e.line(),
            e.column()
        ))
    })
}

/// The file's text and its parsed list; no file is the empty text and list.
fn load(path: &Path) -> Result<(String, OwnerFile), SettingsError> {
    match read_optional(path)? {
        None => Ok((String::new(), OwnerFile::default())),
        Some(raw) => {
            let file = parse(&raw)?;
            Ok((raw, file))
        }
    }
}

/// `{"projects": [<project>, ...]}`, hidden projects included and flagged.
///
/// What: no file is an empty list: the owner has made no project. A file
/// that cannot be read or parsed is [`SettingsError::Failed`], never an
/// empty list.
/// Test: `tests::list_includes_hidden_projects_flagged`,
/// `tests::a_malformed_list_is_a_failure_not_an_empty_list`,
/// `tests::a_discovered_entry_never_appears`.
pub fn list_at(path: &Path) -> Result<Value, SettingsError> {
    let (raw, file) = load(path)?;
    let revision = revision_of(&raw);
    let projects: Vec<Value> = file.projects.iter().map(|p| p.view(&revision)).collect();
    Ok(json!({ "projects": projects }))
}

/// The project `id`, as [`Project::view`] prints it.
///
/// # Errors
///
/// [`SettingsError::NotFound`] for an id the list does not hold.
/// Test: `tests::get_returns_one_project_and_an_unknown_id_is_not_found`.
pub fn get_at(path: &Path, id: &str) -> Result<Value, SettingsError> {
    let (raw, file) = load(path)?;
    file.projects
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.view(&revision_of(&raw)))
        .ok_or_else(|| unknown(id))
}

/// Apply `action` to the list at `path`; the project it created or changed.
///
/// What: the action is checked first ([`Action::checked`]: roots, titles,
/// a known instance for `link`). Then, under one file lock, an update's
/// `revision` is compared with the file's ([`SettingsError::StaleRevision`]
/// on a mismatch, writing nothing), the change is applied and the file is
/// written with a fresh `write_id`, so its revision is new. An update with
/// no `revision` is [`SettingsError::Invalid`]; a create needs none. The
/// answer is the written project with the new revision, taken from the text
/// written, not from a second read.
/// Test: `tests::create_returns_a_random_id_and_the_full_project`,
/// `tests::a_stale_revision_is_refused_and_writes_nothing`,
/// `tests::an_update_without_a_revision_is_invalid`,
/// `tests::a_lost_race_is_stale_and_keeps_the_winner`,
/// `tests::inverse_and_no_op_writes_never_repeat_a_revision`.
pub fn set_at(
    path: &Path,
    assistants_root: &Path,
    action: Action,
    revision: Option<&str>,
) -> Result<Value, SettingsError> {
    set_with_clock(path, assistants_root, action, revision, Utc::now)
}

// #14120: the seam that lets a test hold the clock still.
/// [`set_at`], reading the time from `clock` once, under the file lock.
/// Test: `tests::hide_then_show_at_one_instant_never_repeats_a_revision`.
fn set_with_clock(
    path: &Path,
    assistants_root: &Path,
    action: Action,
    revision: Option<&str>,
    clock: impl FnOnce() -> DateTime<Utc>,
) -> Result<Value, SettingsError> {
    if matches!(action, Action::Update { .. }) && revision.is_none() {
        return Err(SettingsError::Invalid(format!(
            "`{}` needs the `revision` the list was read at",
            action.name()
        )));
    }
    let action = action.checked(assistants_root)?;
    let mut answer = None;
    // #14069: compare the revision and write under one file lock.
    crate::state_writer::atomic_update(path, |existing| {
        let raw = match existing {
            None => "",
            Some(bytes) => std::str::from_utf8(bytes).map_err(|_| {
                SettingsError::Failed("the owner project list is not UTF-8 text".into())
            })?,
        };
        if let Some(revision) = revision
            && revision_of(raw) != revision
        {
            return Err(SettingsError::StaleRevision("project list").into());
        }
        let mut file = match existing {
            None => OwnerFile::default(),
            Some(_) => parse(raw)?,
        };
        let id = action.apply(&mut file, clock())?;
        // #14120: two writes in one second that cancel out must still differ.
        file.write_id = uuid::Uuid::new_v4().simple().to_string();
        let text = serde_json::to_string_pretty(&file).map_err(|e| {
            SettingsError::Failed(format!("the owner project list cannot be written: {e}"))
        })? + "\n";
        let written = revision_of(&text);
        answer = file
            .projects
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.view(&written));
        Ok(Some(text.into_bytes()))
    })
    .map_err(|e| match e.downcast::<SettingsError>() {
        Ok(typed) => typed,
        Err(other) => SettingsError::Failed(format!(
            "`{}` could not be written: {other}",
            path.display()
        )),
    })?;
    answer.ok_or_else(|| SettingsError::Failed("the written project is missing".into()))
}

/// `ta settings projects <verb>`, after the family was parsed.
///
/// What: `list`, `get --id`, and `set --action …` ([`Action::from_flags`])
/// with `--revision` for every action but `create`.
/// Test: `tests::the_cli_parses_every_action`.
pub(crate) fn run(verb: &str, flags: &mut Flags) -> Result<Value, SettingsError> {
    let path = owner_projects_path()?;
    match verb {
        "list" => no_more(flags).and_then(|()| list_at(&path)),
        "get" => {
            let id = required(flags, "--id")?;
            no_more(flags)?;
            get_at(&path, &id)
        }
        "set" => {
            let revision = flags.remove("--revision");
            let action = Action::from_flags(flags)?;
            no_more(flags)?;
            let root = crate::assistants::assistants_root()
                .map_err(|e| SettingsError::Failed(format!("assistant homes: {e}")))?;
            set_at(&path, &root, action, revision.as_deref())
        }
        _ => Err(SettingsError::Usage(format!("no verb `projects {verb}`"))),
    }
}
