//! Palace ids reserved for the service's own folders, and the root choice
//! that depends on them (#14581).
//!
//! Why: a palace is the folder `<data root>/<id>`, and trusty-memory keeps
//! folders of its own in the same place. One list says which ids those are, so
//! every way to make a palace refuses the same ones, and the root choice can
//! tell the service's `palaces` folder from a palace that has that id.
//! What: [`RESERVED_PALACE_IDS`] and [`check_new_palace_id`] (the rule for NEW
//! ids; an existing palace is never checked), [`palace_ids_in`], and
//! [`palace_layout_problem`], the text for palaces the chosen root leaves out.
//! The root choice itself is [`crate::palace_alias::palace_registry_dir_from`].
//! Nothing here moves, writes or deletes a file.
//! Test: `palace_reserved::tests`.

use std::io;
use std::path::Path;

use crate::slug::slugify_string;

/// The folder of a nested install that holds one folder per palace.
pub const PALACES_DIR: &str = "palaces";
/// The folder of the prompt logs and the launchd logs.
pub const LOGS_DIR: &str = "logs";
/// The folder of the migration and manual backups (ADR-0067).
pub const BACKUPS_DIR: &str = "backups";

/// Every palace id the service keeps for a folder of its own.
///
/// What: folders only. The service's files in the data root all have a `.` or
/// a `_` in their name, which no valid palace id can have.
/// Test: `every_reserved_id_is_a_normalised_valid_id`.
pub const RESERVED_PALACE_IDS: [&str; 3] = [PALACES_DIR, LOGS_DIR, BACKUPS_DIR];

const PALACE_JSON: &str = "palace.json";

/// A new palace was refused because its id is reserved (#14581).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservedPalaceIdError {
    /// The id as the caller sent it.
    pub id: String,
}

impl std::fmt::Display for ReservedPalaceIdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "palace id {:?} is reserved: trusty-memory uses the names {} for its own folders; \
             choose another id",
            self.id,
            RESERVED_PALACE_IDS.join(", ")
        )
    }
}

impl std::error::Error for ReservedPalaceIdError {}

/// Whether `id` names one of the service's own folders, in any spelling.
///
/// What: compares each path component of `id` after [`slugify_string`], the
/// rule derived ids go through, so case, `_`, spaces and `.git` do not matter.
/// Test: `every_spelling_of_a_reserved_id_is_refused`,
/// `ordinary_ids_are_accepted`.
pub fn is_reserved_palace_id(id: &str) -> bool {
    id.split(['/', '\\'])
        .any(|part| RESERVED_PALACE_IDS.contains(&slugify_string(part).as_str()))
}

/// Refuse `id` for a NEW palace when it is reserved.
///
/// Why: call it only once the palace is known to be absent. A palace that
/// already has such an id stays readable, writable and renameable.
/// Test: `every_spelling_of_a_reserved_id_is_refused`.
pub fn check_new_palace_id(id: &str) -> Result<(), ReservedPalaceIdError> {
    if is_reserved_palace_id(id) {
        return Err(ReservedPalaceIdError { id: id.to_string() });
    }
    Ok(())
}

/// Names of the folders directly in `dir` that hold a `palace.json`, sorted.
///
/// What: skips the internal `__` palaces and hidden folders. A missing `dir`
/// holds none; any other failure to read is an error, never "none".
/// Test: `palace_ids_in_lists_palaces_only`,
/// `palace_ids_in_reports_an_unreadable_folder`.
pub fn palace_ids_in(dir: &Path) -> io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("__") || name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() && path.join(PALACE_JSON).try_exists()? {
            ids.push(name);
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

/// Whether `<data_dir>/palaces` is a palace of a flat install, not the folder
/// of a nested one (#14581).
///
/// What: true when the folder has a `palace.json` of its own and either other
/// palaces lie beside it, or none lie inside it. A nested install has no
/// `palace.json` there. What cannot be read counts as nested, the choice made
/// before this check existed.
/// Test: `a_palace_named_like_the_folder_keeps_the_flat_root`,
/// `an_unreadable_folder_keeps_the_nested_root`.
pub(crate) fn palaces_dir_is_a_palace(data_dir: &Path) -> bool {
    let folder = data_dir.join(PALACES_DIR);
    if !matches!(folder.join(PALACE_JSON).try_exists(), Ok(true)) {
        return false;
    }
    // #14581: a listing error keeps the nested root; `palace_layout_problem`
    // then reports it as "could not check".
    let beside = palace_ids_in(data_dir)
        .is_ok_and(|ids| ids.iter().any(|id| !id.eq_ignore_ascii_case(PALACES_DIR)));
    beside || palace_ids_in(&folder).is_ok_and(|ids| ids.is_empty())
}

/// What is wrong with the palaces under `registry_dir`, the root in use.
///
/// Why: a palace with the id `palaces` on a flat install shares its folder
/// with the service, so palaces can lie on both levels while only one level is
/// served. Health and the log say so instead of reporting a short list as good.
/// What: `None` when every palace is served. Otherwise one text that names the
/// palaces left out and the way back; also when the check itself failed. A
/// nested root (`<data>/palaces`) leaves out every palace in `<data>`, so that
/// folder is listed too; a flat root costs one or two file probes.
/// Test: `the_layout_text_names_palaces_inside_the_folder`,
/// `the_layout_text_names_a_palace_the_nested_root_leaves_out`,
/// `a_nested_root_names_every_palace_beside_it`,
/// `the_layout_check_reports_its_own_failure`,
/// `a_nested_root_that_cannot_list_its_data_folder_could_not_check`,
/// `a_layout_that_serves_every_palace_has_no_problem`.
pub fn palace_layout_problem(registry_dir: &Path) -> Option<String> {
    match layout_problem(registry_dir) {
        Ok(problem) => problem,
        Err(e) => Some(format!(
            "could not check whether every palace in {} is served: {e}",
            registry_dir.display()
        )),
    }
}

fn layout_problem(registry_dir: &Path) -> io::Result<Option<String>> {
    let nested = registry_dir.file_name().is_some_and(|n| n == PALACES_DIR);
    if let Some(data_dir) = registry_dir.parent().filter(|_| nested) {
        // #14581: a nested root leaves out every palace in the data folder, not
        // only `palaces`; a listing that fails is "could not check", never none.
        let left_out = palace_ids_in(data_dir)?;
        if !left_out.is_empty() {
            return Ok(Some(left_out_of_nested_root(
                registry_dir,
                data_dir,
                &left_out,
            )));
        }
    }
    let root = registry_dir.display();
    let folder = registry_dir.join(PALACES_DIR);
    if !folder.is_dir() || !folder.join(PALACE_JSON).try_exists()? {
        return Ok(None);
    }
    let hidden = palace_ids_in(&folder)?;
    if hidden.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "{} palace(s) in {} are not served: {}. They lie inside the palace \"{PALACES_DIR}\". \
         Nothing was moved or deleted. To serve them: stop trusty-memory, move each of these \
         folders into {root}, start trusty-memory, then rename the palace \"{PALACES_DIR}\". Where \
         a palace with the same id is already in {root}, move the folder outside the data folder \
         instead; two palaces cannot share an id",
        hidden.len(),
        folder.display(),
        hidden.join(", ")
    )))
}

/// The text for the palaces in `data_dir` that the nested root `registry_dir`
/// leaves out (#14581).
///
/// What: `palaces` in `left_out` is the palace whose files lie in the root
/// itself; every other id is a palace folder beside the root. One sentence
/// group for each kind, joined by `; `.
/// Test: `the_layout_text_names_a_palace_the_nested_root_leaves_out`,
/// `a_nested_root_names_every_palace_beside_it`.
fn left_out_of_nested_root(registry_dir: &Path, data_dir: &Path, left_out: &[String]) -> String {
    let root = registry_dir.display();
    let mut parts = Vec::new();
    if left_out.iter().any(|id| id == PALACES_DIR) {
        parts.push(format!(
            "the palace \"{PALACES_DIR}\" is not served: its files lie directly in {root}, \
             beside the folders of the other palaces. Nothing was moved or deleted. To serve \
             it: stop trusty-memory, make the folder {root}/{PALACES_DIR}, move {PALACE_JSON} \
             and the palace's own files (identity.txt, *.redb except activity.redb) from {root} \
             into it, then start trusty-memory"
        ));
    }
    let beside: Vec<&str> = left_out
        .iter()
        .map(String::as_str)
        .filter(|id| *id != PALACES_DIR)
        .collect();
    if !beside.is_empty() {
        parts.push(format!(
            "{} palace(s) in {} are not served: {}. They lie beside {root}, the palace root in \
             use. Nothing was moved or deleted. To serve them: stop trusty-memory, move each of \
             these folders into {root}, then start trusty-memory. Where a palace with the same \
             id is already in {root}, move the folder outside the data folder instead; two \
             palaces cannot share an id",
            beside.len(),
            data_dir.display(),
            beside.join(", ")
        ));
    }
    parts.join("; ")
}

#[cfg(test)]
#[path = "palace_reserved_tests.rs"]
mod tests;
