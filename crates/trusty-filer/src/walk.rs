//! Finds the files a job may move, and says why the others stay.

use std::fs::Metadata;
use std::path::{Path, PathBuf};

use crate::error::FilerError;
use crate::facts::{Facts, Place};
use crate::model::{Skip, SkipReason};
use crate::names::{has_hidden_flag, is_dot_name, is_readme, is_skill_file};

/// A file the rules may look at.
pub(crate) struct Found {
    pub path: PathBuf,
    /// Relative to its source folder.
    pub rel: String,
    pub name: String,
    pub meta: Metadata,
}

/// Lists the files under `source`, sorted by path within each folder.
///
/// Why: an own walk, because a folder must be judged before it is opened.
/// `walkdir` opens a folder before its filter runs, and opening one that is
/// only in the cloud downloads its listing.
/// What: adds each entry that stays to `skipped`. A folder that stays is not
/// entered, and a subfolder with an unanswered volume, cloud or package check
/// stays.
/// Test: `protected_entries_are_skipped_with_a_reason`,
/// `an_unreadable_subfolder_is_skipped_and_the_rest_planned`.
pub(crate) fn walk(
    facts: &Facts<'_>,
    source: &Path,
    home: &Place,
    skipped: &mut Vec<Skip>,
) -> Vec<Found> {
    let mut found = Vec::new();
    let mut pending = vec![(source.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        let entries = match list(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                skipped.push(skip(&dir, unreadable(&e)));
                continue;
            }
        };
        let has_skill = entries
            .iter()
            .any(|(path, _)| file_name(path).is_some_and(is_skill_file));
        if has_skill {
            skipped.push(skip(&dir, SkipReason::SkillFolder));
            continue;
        }
        let mut folders = Vec::new();
        for (path, meta) in entries {
            let meta = match meta {
                Ok(meta) => meta,
                Err(e) => {
                    skipped.push(skip(&path, unreadable(&e)));
                    continue;
                }
            };
            if let Some(reason) = judge(facts, &path, &meta, home) {
                skipped.push(skip(&path, reason));
                continue;
            }
            // `judge` skips a name that is not UTF-8.
            let Some(name) = file_name(&path).map(str::to_string) else {
                continue;
            };
            let rel = format!("{prefix}{name}");
            if meta.is_dir() {
                folders.push((path, format!("{rel}/")));
            } else {
                found.push(Found {
                    path,
                    rel,
                    name,
                    meta,
                });
            }
        }
        pending.extend(folders.into_iter().rev());
    }
    found
}

type Listed = (PathBuf, std::io::Result<Metadata>);

fn list(dir: &Path) -> std::io::Result<Vec<Listed>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        // `DirEntry::metadata` does not follow a symlink.
        out.push((entry.path(), entry.metadata()));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Why an entry stays, or `None`. The cloud-only test comes before anything
/// that would open the entry.
fn judge(facts: &Facts<'_>, path: &Path, meta: &Metadata, home: &Place) -> Option<SkipReason> {
    let Some(name) = file_name(path) else {
        return Some(SkipReason::NameNotUtf8);
    };
    if is_dot_name(name) || has_hidden_flag(meta) {
        return Some(SkipReason::Hidden);
    }
    if meta.file_type().is_symlink() {
        return Some(SkipReason::Symlink);
    }
    if facts.host.is_dataless(path, meta) {
        return Some(SkipReason::Dataless);
    }
    if meta.is_dir() {
        return judge_folder(facts, path, home).unwrap_or_else(|e| {
            Some(SkipReason::Unreadable {
                detail: e.to_string(),
            })
        });
    }
    if !meta.is_file() {
        Some(SkipReason::NotAFile)
    } else if is_readme(name) {
        Some(SkipReason::Readme)
    } else {
        None
    }
}

fn judge_folder(
    facts: &Facts<'_>,
    path: &Path,
    home: &Place,
) -> Result<Option<SkipReason>, FilerError> {
    if facts.is_package(path)? {
        return Ok(Some(SkipReason::Package));
    }
    let place = facts.place(path)?;
    Ok(if place.volume != home.volume {
        Some(SkipReason::OtherVolume)
    } else if place.cloud != home.cloud {
        Some(SkipReason::CloudEdge)
    } else {
        None
    })
}

fn file_name(path: &Path) -> Option<&str> {
    path.file_name().and_then(|n| n.to_str())
}

fn unreadable(e: &std::io::Error) -> SkipReason {
    SkipReason::Unreadable {
        detail: e.to_string(),
    }
}

pub(crate) fn skip(path: &Path, reason: SkipReason) -> Skip {
    Skip {
        path: path.to_path_buf(),
        reason,
    }
}
