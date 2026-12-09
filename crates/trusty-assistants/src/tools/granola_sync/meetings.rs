//! Counts and the newest date from the meetings directory (#12986).
//!
//! Why: the file names carry meeting titles, so this module returns only
//! counts and the `YYYY-MM-DD` prefix of the newest name.
//! What: [`scan`] expects `<dir>/<YYYY>-W<nn>/<YYYY-MM-DD>-<slug>.md`. A
//! hidden entry is skipped; any other entry outside that shape, a symlink
//! included, is reported once and degrades the check. Names are listed, never
//! opened.
//! Test: `super::tests::an_empty_meetings_directory_degrades`,
//! `super::tests::an_unrecognised_meetings_entry_degrades`.

use std::path::Path;

use super::evidence::{EntryKind, list_dir};
use super::{MAX_DIR_ENTRIES, Reasons};

/// What the meetings directory holds.
#[derive(Debug, Default)]
pub(super) struct Scan {
    pub(super) week_folders: usize,
    pub(super) meeting_files: usize,
    pub(super) newest_date: Option<String>,
}

/// Count the week folders and meeting files under `dir`.
///
/// What: a listing fault, no meeting file at all, or an entry outside the
/// shape adds a reason; the counts stay what was read.
/// Test: `super::tests::an_empty_meetings_directory_degrades`,
/// `super::tests::a_missing_meetings_directory_degrades`.
pub(super) fn scan(dir: &Path, reasons: &mut Reasons) -> Scan {
    let mut scan = Scan::default();
    let weeks = match list_dir(dir, MAX_DIR_ENTRIES) {
        Ok(entries) => entries,
        Err(fault) => {
            reasons.fault("meetings_dir", fault);
            return scan;
        }
    };
    let mut unrecognised = false;
    for week in weeks.iter().filter(|e| !e.name.starts_with('.')) {
        if week.kind != EntryKind::Dir || !is_week(&week.name) {
            unrecognised = true;
            continue;
        }
        scan.week_folders += 1;
        let files = match list_dir(&dir.join(&week.name), MAX_DIR_ENTRIES) {
            Ok(files) => files,
            Err(fault) => {
                reasons.fault("meetings_dir", fault);
                return scan;
            }
        };
        for file in files.iter().filter(|e| !e.name.starts_with('.')) {
            let date = if file.kind == EntryKind::File {
                meeting_date(&file.name)
            } else {
                None
            };
            let Some(date) = date else {
                unrecognised = true;
                continue;
            };
            scan.meeting_files += 1;
            // `None < Some(_)`, and `YYYY-MM-DD` sorts by date.
            if scan.newest_date.as_deref() < Some(date) {
                scan.newest_date = Some(date.to_string());
            }
        }
    }
    if unrecognised {
        reasons.note("meetings_dir", "holds an entry outside the expected shape");
    }
    if scan.meeting_files == 0 {
        reasons.note("meetings_dir", "holds no meeting file");
    }
    scan
}

/// True for `YYYY-Wnn` with a week from 01 to 53.
fn is_week(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() != 8 || b[4] != b'-' || b[5] != b'W' {
        return false;
    }
    if !digits_at(b, &[0, 1, 2, 3, 6, 7]) {
        return false;
    }
    let week = u32::from(b[6] - b'0') * 10 + u32::from(b[7] - b'0');
    (1..=53).contains(&week)
}

/// The `YYYY-MM-DD` of `YYYY-MM-DD-<slug>.md`, or `None` outside that shape.
fn meeting_date(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".md")?;
    let date = stem.get(..10)?;
    let slug = stem.get(10..)?.strip_prefix('-')?;
    if slug.is_empty() || !is_date(date) {
        return None;
    }
    Some(date)
}

/// True for `YYYY-MM-DD` with a month 01-12 and a day 01-31.
fn is_date(date: &str) -> bool {
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    if !digits_at(b, &[0, 1, 2, 3, 5, 6, 8, 9]) {
        return false;
    }
    let two = |i: usize| u32::from(b[i] - b'0') * 10 + u32::from(b[i + 1] - b'0');
    (1..=12).contains(&two(5)) && (1..=31).contains(&two(8))
}

/// True when every byte of `b` at `at` is an ASCII digit; `b` is long enough.
fn digits_at(b: &[u8], at: &[usize]) -> bool {
    at.iter().all(|&i| b[i].is_ascii_digit())
}
