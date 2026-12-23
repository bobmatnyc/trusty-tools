//! The write actions on the owner-made project list (#14069).
//!
//! Why: the native app edits a project one owner action at a time, and each
//! action has its own refusals.
//! What: an [`Action`] is a create or an update of one project by id.
//! [`Action::from_flags`] reads it from `ta settings projects set` flags,
//! [`Action::checked`] validates it outside the file lock (roots must pass
//! [`super::roots::checked`], `link` needs a known instance) and
//! [`Action::apply`] changes the parsed list under the lock. There is no
//! delete action.
//! Test: `super::tests`.

use std::path::Path;

use chrono::{DateTime, Utc};

use super::roots;
use super::{OwnerFile, Project, unknown};
use crate::settings::cli::{Flags, required};
use crate::settings::{SettingsError, instance_home};

/// One change to an existing project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Set the title.
    Rename(String),
    /// Flag the project hidden.
    Hide,
    /// Clear the hidden flag.
    Show,
    /// Add a root directory.
    AddRoot(String),
    /// Remove a root directory.
    RemoveRoot(String),
    /// Grant an assistant instance access to the project.
    Link(String),
    /// Withdraw an assistant instance's access.
    Unlink(String),
}

/// One owner action on the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Make a project; the server picks its id.
    Create { title: String, roots: Vec<String> },
    /// Change the project `id`.
    Update { id: String, change: Change },
}

/// A fresh project id: `prj_` and a random v4 UUID, never a title or a path.
/// Test: `super::tests::create_returns_a_random_id_and_the_full_project`.
pub fn new_id() -> String {
    format!("prj_{}", uuid::Uuid::new_v4().simple())
}

/// A trimmed title, or the refusal for a blank one.
fn title(raw: &str) -> Result<String, SettingsError> {
    let title = raw.trim();
    if title.is_empty() {
        return Err(SettingsError::Invalid("a project needs a title".into()));
    }
    Ok(title.to_owned())
}

impl Action {
    /// The action's name as the client sends it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Create { .. } => "create",
            Self::Update { change, .. } => match change {
                Change::Rename(_) => "rename",
                Change::Hide => "hide",
                Change::Show => "show",
                Change::AddRoot(_) => "add-root",
                Change::RemoveRoot(_) => "remove-root",
                Change::Link(_) => "link",
                Change::Unlink(_) => "unlink",
            },
        }
    }

    /// The action `--action` names, with the flags it takes.
    ///
    /// What: `create` takes `--title` and an optional `--roots`, a JSON array
    /// of paths; every other action takes `--id` and one value flag
    /// (`--title`, `--path` or `--assistant`) or none (`hide`, `show`).
    ///
    /// # Errors
    ///
    /// [`SettingsError::Usage`] for an unknown action or a missing flag;
    /// [`SettingsError::Invalid`] for a `--roots` that is not an array of
    /// strings.
    /// Test: `super::tests::the_cli_parses_every_action`.
    pub(crate) fn from_flags(flags: &mut Flags) -> Result<Self, SettingsError> {
        let action = required(flags, "--action")?;
        if action == "create" {
            let title = required(flags, "--title")?;
            let roots = match flags.remove("--roots") {
                None => Vec::new(),
                Some(raw) => serde_json::from_str::<Vec<String>>(&raw).map_err(|e| {
                    SettingsError::Invalid(format!("`roots` must be an array of paths: {e}"))
                })?,
            };
            return Ok(Self::Create { title, roots });
        }
        let change = match action.as_str() {
            "rename" => Change::Rename(required(flags, "--title")?),
            "hide" => Change::Hide,
            "show" => Change::Show,
            "add-root" => Change::AddRoot(required(flags, "--path")?),
            "remove-root" => Change::RemoveRoot(required(flags, "--path")?),
            "link" => Change::Link(required(flags, "--assistant")?),
            "unlink" => Change::Unlink(required(flags, "--assistant")?),
            other => {
                return Err(SettingsError::Usage(format!(
                    "no project action `{other}`; one of create, rename, hide, show, \
                     add-root, remove-root, link, unlink"
                )));
            }
        };
        let id = required(flags, "--id")?;
        Ok(Self::Update { id, change })
    }

    /// The action with its values checked and normalized.
    ///
    /// What: titles are trimmed and must not be blank; a created or added
    /// root becomes its canonical form ([`roots::checked`]), and two equal
    /// roots in one create are [`SettingsError::Duplicate`]; a removed root
    /// is matched in canonical form when it still resolves ([`roots::lookup`]);
    /// a linked assistant must be a known instance under `assistants_root`
    /// ([`instance_home`]: [`SettingsError::NotFound`] otherwise). Nothing
    /// here reads or writes the list.
    /// Test: `super::tests::bad_roots_are_invalid`,
    /// `super::tests::a_duplicate_root_in_one_create_is_refused`,
    /// `super::tests::link_needs_a_known_instance`.
    pub fn checked(self, assistants_root: &Path) -> Result<Self, SettingsError> {
        Ok(match self {
            Self::Create { title: raw, roots } => {
                let mut canonical: Vec<String> = Vec::with_capacity(roots.len());
                for root in &roots {
                    let root = roots::checked(root)?;
                    if canonical.contains(&root) {
                        return Err(duplicate_root(&root));
                    }
                    canonical.push(root);
                }
                Self::Create {
                    title: title(&raw)?,
                    roots: canonical,
                }
            }
            Self::Update { id, change } => {
                let change = match change {
                    Change::Rename(raw) => Change::Rename(title(&raw)?),
                    Change::AddRoot(raw) => Change::AddRoot(roots::checked(&raw)?),
                    Change::RemoveRoot(raw) => Change::RemoveRoot(roots::lookup(&raw)),
                    Change::Link(raw) => {
                        instance_home(assistants_root, &raw)?;
                        Change::Link(raw)
                    }
                    other => other,
                };
                Self::Update { id, change }
            }
        })
    }

    /// Apply the checked action to `file` at `now`; the project's id.
    ///
    /// What: a create appends a new project with a fresh [`new_id`]. An
    /// update of an id the list does not hold is [`SettingsError::NotFound`];
    /// a root or an assistant already present is [`SettingsError::Duplicate`];
    /// removing a root or an assistant that is absent is
    /// [`SettingsError::NotFound`]. Every update sets `updated_at`.
    /// Test: `super::tests::each_update_action_changes_only_its_field`,
    /// `super::tests::an_unknown_id_is_not_found`,
    /// `super::tests::a_duplicate_root_or_link_is_refused`,
    /// `super::tests::removing_an_absent_root_or_assistant_is_not_found`.
    pub fn apply(self, file: &mut OwnerFile, now: DateTime<Utc>) -> Result<String, SettingsError> {
        let (id, change) = match self {
            Self::Create { title, roots } => {
                let mut id = new_id();
                while file.projects.iter().any(|p| p.id == id) {
                    id = new_id();
                }
                file.projects.push(Project {
                    id: id.clone(),
                    title,
                    hidden: false,
                    roots,
                    assistants: Vec::new(),
                    created_at: now,
                    updated_at: now,
                });
                return Ok(id);
            }
            Self::Update { id, change } => (id, change),
        };
        let project = file
            .projects
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| unknown(&id))?;
        match change {
            Change::Rename(title) => project.title = title,
            Change::Hide => project.hidden = true,
            Change::Show => project.hidden = false,
            Change::AddRoot(root) => add(&mut project.roots, root, duplicate_root)?,
            Change::RemoveRoot(root) => remove(&mut project.roots, &root, "root")?,
            Change::Link(name) => add(&mut project.assistants, name, |name| {
                SettingsError::Duplicate(format!("`{name}` is already linked to this project"))
            })?,
            Change::Unlink(name) => remove(&mut project.assistants, &name, "linked assistant")?,
        }
        project.updated_at = now;
        Ok(id)
    }
}

/// The refusal for a root a project already holds.
fn duplicate_root(root: &str) -> SettingsError {
    SettingsError::Duplicate(format!("`{root}` is already a root of this project"))
}

/// Push `value` onto `list`, or refuse it with `taken` when present.
fn add(
    list: &mut Vec<String>,
    value: String,
    taken: impl FnOnce(&str) -> SettingsError,
) -> Result<(), SettingsError> {
    if list.contains(&value) {
        return Err(taken(&value));
    }
    list.push(value);
    Ok(())
}

/// Remove `value` from `list`, or refuse its absence naming `what`.
fn remove(list: &mut Vec<String>, value: &str, what: &str) -> Result<(), SettingsError> {
    let before = list.len();
    list.retain(|v| v != value);
    if list.len() == before {
        return Err(SettingsError::NotFound(format!(
            "`{value}` is not a {what} of this project"
        )));
    }
    Ok(())
}
