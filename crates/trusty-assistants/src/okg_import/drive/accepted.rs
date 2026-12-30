//! The list of a dry run that the owner accepted. #14482
//!
//! Why: the owner's yes is about the files they were shown. A real run must
//! read those and no others, also when the Drive changed in between.
//! What: [`Accepted::read`] takes the file `--list-file` of a dry run wrote,
//! if its seal still fits its text, the assistant, the account and the
//! leave-out list. The seal finds a changed or a cut list; it is no
//! protection against somebody who makes a new seal on purpose.
//! Test: `tests/accepted_tests.rs`.

use std::collections::BTreeMap;
use std::path::Path;

use trusty_gworkspace::api::drive_reader::{DocKind, DriveItem};

use super::super::text::line;
use super::DriveError;
use super::leave_out::private;
use super::report::{HEAD, SEAL, STANDS, TAKEN, seal_of};
use super::select::Places;

/// One file as the owner saw it.
struct Row {
    state: String,
    sort: String,
    parent: String,
    name: String,
}

/// What the accepted list says about a file of the Drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// It was shown as one to import, at this place and with this name.
    Taken,
    /// It was, but in another folder.
    Moved,
    /// It was not.
    Unknown,
}

pub(super) struct Accepted {
    /// By file id.
    files: BTreeMap<String, Row>,
    /// Folder id to path.
    folders: BTreeMap<String, String>,
    pub(super) seal: String,
}

impl Accepted {
    /// Read the list at `path`, made for `made_for`.
    ///
    /// # Errors
    /// `Accepted` for a list that is missing, open to others, without a seal
    /// or changed since, or that was made for something else.
    /// Test: `a_missing_or_changed_accepted_list_stops_the_run`.
    pub(super) fn read(path: &Path, made_for: &str) -> Result<Accepted, DriveError> {
        let raw = private(path).map_err(|_| DriveError::Accepted)?;
        Accepted::parse(&raw, made_for).ok_or(DriveError::Accepted)
    }

    fn parse(raw: &str, made_for: &str) -> Option<Accepted> {
        let (text, seal) = raw.strip_suffix('\n')?.rsplit_once('\n')?;
        let text = format!("{text}\n");
        let seal = seal.strip_prefix(SEAL)?.to_string();
        if seal != seal_of(&text, made_for) {
            return None;
        }
        let (mut files, mut folders) = (BTreeMap::new(), BTreeMap::new());
        for row in text.strip_prefix(HEAD)?.lines() {
            let cells: Vec<&str> = row.split('\t').collect();
            let [state, _, sort, _, id, parent, folder, name] = cells.as_slice() else {
                return None;
            };
            let row = Row {
                state: state.to_string(),
                sort: sort.to_string(),
                parent: parent.to_string(),
                name: name.to_string(),
            };
            files.insert(id.to_string(), row);
            if !parent.is_empty() {
                folders.insert(parent.to_string(), folder.to_string());
            }
        }
        Some(Accepted {
            files,
            folders,
            seal,
        })
    }

    /// Whether `item` may be read. A new text in the same file is the same
    /// file; a new name is one the owner has not seen.
    ///
    /// Test: `a_file_that_is_not_in_the_accepted_list_waits`.
    pub(super) fn verdict(&self, item: &DriveItem) -> Verdict {
        let Some(row) = self.files.get(&item.id) else {
            return Verdict::Unknown;
        };
        let sort = item.kind.map(DocKind::as_str);
        let shown = TAKEN.contains(&row.state.as_str())
            && sort == Some(row.sort.as_str())
            && line(&item.name) == row.name;
        if !shown {
            return Verdict::Unknown;
        }
        match item.parent.as_deref().unwrap_or_default() == row.parent {
            true => Verdict::Taken,
            false => Verdict::Moved,
        }
    }

    /// How many folders of the list have another path in `places`. One that
    /// is gone does not count: no file can be in it.
    ///
    /// Test: `a_folder_with_another_path_than_accepted_stops_the_run`.
    pub(super) fn moved(&self, places: &Places) -> usize {
        let other = |(id, was): &(&String, &String)| {
            let now = places.path(id);
            now.is_some_and(|(path, _)| line(&path) != **was)
        };
        self.folders.iter().filter(other).count()
    }

    /// The files that are left out while an entry of them stands.
    pub(super) fn standing(&self) -> impl Iterator<Item = &str> {
        let rows = self.files.iter().filter(|(_, r)| r.state == STANDS);
        rows.map(|(id, _)| id.as_str())
    }
}
