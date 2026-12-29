//! The owner's list of Drive folders that stay out of the import. #14482
//!
//! Why: the owner decided folder by folder what an assistant may know. A
//! list that is missing, open to others or in another form must stop the
//! run: it never means "leave nothing out".
//! What: one private file, mode 600. Each line is `reason<TAB>folder path from
//! the top`, the levels apart by ` / `; `#` starts a comment, and a line
//! `=word<TAB>number` is a count of the draft and is passed over. A folder
//! covers its subfolders; the longest listed path gives the reason. Names
//! compare in one Unicode form and with single spaces. An error names the
//! number of a line, never its text.
//! Test: `a_list_that_is_not_surely_whole_is_refused`,
//! `the_longest_listed_folder_gives_the_reason`.

use std::collections::BTreeSet;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use unicode_normalization::UnicodeNormalization;

/// What stands between two levels of a folder path.
const LEVEL: &str = " / ";

/// Why a leave-out list cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ListError {
    #[error("the leave-out list is missing, a link, or cannot be read; nothing was asked for")]
    Unreadable,
    #[error("the leave-out list is open to others; give it mode 600")]
    OpenToOthers,
    #[error("line {0} of the leave-out list has an unknown form")]
    Form(usize),
    #[error("the leave-out list names no folder")]
    Empty,
}

struct Row {
    line: usize,
    reason: String,
    path: String,
}

/// The text of the private file at `path`, for either list of the owner.
///
/// # Errors
/// `Unreadable` or `OpenToOthers`.
pub(super) fn private(path: &Path) -> Result<String, ListError> {
    let unread = |_| ListError::Unreadable;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        // A pipe in place of the file must not hold the run.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(unread)?;
    let meta = file.metadata().map_err(unread)?;
    if !meta.is_file() {
        return Err(ListError::Unreadable);
    }
    if meta.mode() & 0o077 != 0 {
        return Err(ListError::OpenToOthers);
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw).map_err(unread)?;
    Ok(raw)
}

/// The list, and which of its lines a folder has matched.
pub(crate) struct LeaveOut {
    rows: Vec<Row>,
    hit: BTreeSet<usize>,
    /// The SHA-256 of its text: the list a dry run was made with.
    pub(super) hash: String,
}

impl LeaveOut {
    /// Read the list at `path`.
    ///
    /// # Errors
    /// [`ListError`], for anything that is not surely a whole list.
    pub(crate) fn read(path: &Path) -> Result<LeaveOut, ListError> {
        LeaveOut::parse(&private(path)?)
    }

    fn parse(raw: &str) -> Result<LeaveOut, ListError> {
        let word = |s: &str| {
            let good = |b: u8| b.is_ascii_lowercase() || b == b'-';
            !s.is_empty() && s.bytes().all(good)
        };
        let mut rows = Vec::new();
        for (at, text) in raw.split('\n').enumerate() {
            let line = at + 1;
            if text.trim().is_empty() || text.starts_with('#') {
                continue;
            }
            let (reason, value) = text.split_once('\t').ok_or(ListError::Form(line))?;
            let number = value.trim();
            let number = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
            if number && reason.strip_prefix('=').is_some_and(word) {
                continue;
            }
            let path = levels(value);
            if !word(reason) || path.is_empty() {
                return Err(ListError::Form(line));
            }
            rows.push(Row {
                line,
                reason: reason.to_string(),
                path,
            });
        }
        if rows.is_empty() {
            return Err(ListError::Empty);
        }
        Ok(LeaveOut {
            rows,
            hit: BTreeSet::new(),
            hash: super::super::sha256(raw),
        })
    }

    /// The reason that keeps the folder `path` out, `None` when it stays in.
    ///
    /// What: `sure` says that `path` starts at the top. Only then does the
    /// folder count as the listed one: a folder in an unseen place can have
    /// the same end of a path while the real one has a new name.
    /// Test: `an_unseen_folder_does_not_stand_for_a_renamed_one`.
    pub(crate) fn judge(&mut self, path: &str, sure: bool) -> Option<String> {
        let covers = |row: &&Row| {
            path.strip_prefix(&row.path)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(LEVEL))
        };
        let found: Vec<&Row> = self.rows.iter().filter(covers).collect();
        let hits = found.iter().filter(|_| sure);
        self.hit.extend(hits.map(|r| r.line));
        let rank = |r: &Row| (r.path.chars().count(), r.reason.clone(), r.line);
        let best = found.into_iter().max_by_key(|r| rank(r))?;
        Some(best.reason.clone())
    }

    /// Forget which lines have matched, before the folders are read again.
    pub(crate) fn unmark(&mut self) {
        self.hit.clear();
    }

    /// The numbers of the lines whose folder nobody has met.
    ///
    /// Why: a listed folder that was renamed no longer keeps its files out.
    pub(crate) fn unmatched(&self) -> Vec<usize> {
        let lines = self.rows.iter().map(|r| r.line);
        lines.filter(|l| !self.hit.contains(l)).collect()
    }
}

/// `text` in one Unicode form, with single spaces.
fn norm(text: &str) -> String {
    let text: String = text.nfc().collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One folder name. A slash in it is another sign, so that one name never
/// looks like two levels.
fn part(name: &str) -> String {
    norm(name).replace('/', "\u{2215}")
}

/// A written path in the form [`path_of`] gives.
fn levels(path: &str) -> String {
    let parts: Vec<String> = norm(path).split(LEVEL).map(part).collect();
    parts.join(LEVEL)
}

/// The path of the folder names `names`, the top one first.
pub(super) fn path_of<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.map(part).collect::<Vec<_>>().join(LEVEL)
}
