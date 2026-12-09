//! The bounded settings walk behind `tm doctor`'s `hook-interpreter` row
//! (#12500).
//!
//! Why: the row walked `$HOME` to depth 8 through every linked git worktree.
//! On a host with ~600 worktrees each one is a full checkout, so the walk
//! missed the 8 s row deadline and the row read `timed out`, state unknown.
//! What: [`doctor_settings_files`] is `machine_wide_settings_files`'s list
//! with two limits, both applied through `discover_claude_settings_with`'s
//! per-directory predicate: it enters no linked worktree (a directory whose
//! `.git` is a file), and it enters no directory once `deadline` has passed.
//! [`SettingsWalk`] says what was left out, so the row can state it. `tm
//! doctor --fix` still walks the full list.
//! Test: `the_walk_enters_no_linked_worktree_12500`,
//! `a_walk_past_its_deadline_stops_and_says_so_12500`.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// What the bounded walk found, and what it left out.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct SettingsWalk {
    /// The settings files found.
    pub(crate) files: Vec<PathBuf>,
    /// Linked worktrees not entered.
    pub(crate) worktrees_skipped: usize,
    /// The deadline passed before the walk finished.
    pub(crate) cut_short: bool,
}

impl SettingsWalk {
    /// The clause the row appends, when anything was left out.
    pub(crate) fn not_scanned(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.worktrees_skipped > 0 {
            parts.push(format!(
                "{} linked worktree(s) not scanned (`tm doctor --fix` covers them)",
                self.worktrees_skipped
            ));
        }
        if self.cut_short {
            parts.push(
                "the settings walk reached its time bound, so directories it had not \
                 reached were not scanned"
                    .to_string(),
            );
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// The `hook-interpreter` row's settings files, under `deadline` (#12500).
///
/// What: `<project_dir>/.claude/settings{,.local}.json`, plus the home walk.
/// The walk's predicate refuses another device (as `discover_claude_settings`
/// does), a linked worktree, and every directory once `deadline` has passed.
pub(crate) fn doctor_settings_files(
    project_dir: Option<&Path>,
    home: Option<&Path>,
    deadline: Instant,
) -> SettingsWalk {
    let mut set = std::collections::BTreeSet::new();
    if let Some(dir) = project_dir {
        for name in ["settings.json", "settings.local.json"] {
            set.insert(dir.join(".claude").join(name));
        }
    }
    let skipped = Cell::new(0usize);
    let cut_short = Cell::new(false);
    if let Some(home) = home {
        let home_dev = device_of(home);
        let enters = |dir: &Path| {
            if Instant::now() >= deadline {
                cut_short.set(true);
                return false;
            }
            if dir.join(".git").is_file() {
                skipped.set(skipped.get() + 1);
                return false;
            }
            trusty_common::claude_config::same_device(home_dev, device_of(dir))
        };
        set.extend(trusty_common::claude_config::discover_claude_settings_with(
            home,
            trusty_common::claude_config::default_settings_max_depth(),
            &enters,
        ));
    }
    SettingsWalk {
        files: set.into_iter().collect(),
        worktrees_skipped: skipped.get(),
        cut_short: cut_short.get(),
    }
}

/// The `st_dev` of `path`; `None` on error (the walk then enters nothing there).
#[cfg(unix)]
fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.dev())
}

/// No `st_dev` off Unix: one device for every readable path.
#[cfg(not(unix))]
fn device_of(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|_| 0)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn settings(dir: &Path) {
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::write(dir.join(".claude/settings.local.json"), "{}").unwrap();
    }

    /// 🔴 #12500: the walk does not descend into linked worktrees — the cost
    /// that grows with the host's worktree count — and counts them.
    ///
    /// Fails on `origin/main`: there is no bounded walk; the row's list
    /// entered every worktree.
    #[test]
    fn the_walk_enters_no_linked_worktree_12500() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("p");
        settings(&project);
        std::fs::create_dir_all(project.join(".git")).unwrap();
        for n in 0..50 {
            let wt = project.join(".worktrees").join(format!("wt{n}"));
            settings(&wt);
            std::fs::write(wt.join(".git"), "gitdir: /elsewhere\n").unwrap();
        }
        let walk = doctor_settings_files(
            None,
            Some(home.path()),
            Instant::now() + Duration::from_secs(30),
        );
        assert_eq!(
            walk.files,
            vec![project.join(".claude/settings.local.json")],
            "{walk:?}"
        );
        assert_eq!(walk.worktrees_skipped, 50);
        assert!(!walk.cut_short);
        let note = walk.not_scanned().expect("a note");
        assert!(note.contains("50 linked worktree(s) not scanned"), "{note}");
    }

    /// #12500: a walk whose deadline has passed enters nothing more and says
    /// the result is partial; the project's own files are still listed.
    #[test]
    fn a_walk_past_its_deadline_stops_and_says_so_12500() {
        let home = tempfile::tempdir().unwrap();
        settings(&home.path().join("deep/a/b"));
        let project = home.path().join("p");
        let walk = doctor_settings_files(Some(&project), Some(home.path()), Instant::now());
        assert!(walk.cut_short, "{walk:?}");
        assert_eq!(walk.files.len(), 2, "only the project's own two paths");
        assert!(
            walk.not_scanned().is_some_and(|n| n.contains("time bound")),
            "{walk:?}"
        );
    }
}
