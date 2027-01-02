//! A live session's `cwd` keeps the worktree it stands in (#12224).
//!
//! Why: both daemon sweeps protected a tree only through a record's
//! `workspace_path`. `adopt_existing` stores an `Active` record whose `cwd` is
//! the pane's project root and whose `workspace_path` is `None`, so a merged,
//! clean worktree that was such a session's root was removable by the
//! merged-PR reclaim and by the orphan sweep.
//! What: [`live_cwd_of`] reads one record, [`LiveCwds`] is one store read's
//! answer for the orphan sweep, and [`cwd_within`] is the containment test.
//! The reclaim sweep gets the same reads as claims, built in
//! `worktree_claim_source.rs`.
//!
//! # Fail direction
//!
//! Toward keeping. A record is live unless its state is terminal, the rule the
//! guard's `live_roots::session_roots` applies: a record's state is not a
//! liveness signal (#4288), so a running session whose record drifted to
//! `stopped` still keeps its tree. A store that did not load, or a live record
//! whose `cwd` is not an absolute path, means no tree can be shown free of a
//! live session, so every tree is kept and the reason says which it was.
//!
//! Test: `a_live_cwd_covers_only_the_tree_it_stands_in_12224`,
//! `a_live_record_with_no_absolute_cwd_keeps_every_tree_12224`,
//! `a_terminal_records_cwd_keeps_nothing_12224`,
//! `orphan_sweep_spares_a_live_records_cwd_12224`,
//! `orphan_sweep_keeps_every_tree_when_the_store_is_unreadable_12224`.

use std::path::{Path, PathBuf};

use tracing::warn;

use super::manager::SessionManager;
use super::record::SessionRecord;

/// The claim label for a store that could not be read (#12224).
pub(crate) const STORE_UNREADABLE: &str =
    "<unverifiable: the session store could not be read (#12224)>";

/// What one record says about the directory it stands in (#12224).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CwdRead {
    /// A terminal record, so its `cwd` keeps nothing.
    NotLive,
    /// A live record standing in this absolute directory.
    Live(PathBuf),
    /// A live record whose `cwd` cannot be placed; the text says why.
    Unreadable(String),
}

/// Read one record's `cwd` for the sweeps (#12224).
///
/// What: every record whose state is not terminal
/// ([`is_terminal`](super::record::ManagedSessionState::is_terminal), the
/// rule `live_roots::session_roots` uses) is live. A live record's `cwd` that
/// is empty or relative is [`CwdRead::Unreadable`].
/// Test: `a_live_record_with_no_absolute_cwd_keeps_every_tree_12224`,
/// `a_terminal_records_cwd_keeps_nothing_12224`.
pub(crate) fn live_cwd_of(record: &SessionRecord) -> CwdRead {
    // #12224: state is not liveness (#4288); only a terminal record is out.
    if record.state.is_terminal() {
        return CwdRead::NotLive;
    }
    if record.cwd.is_absolute() {
        return CwdRead::Live(record.cwd.clone());
    }
    CwdRead::Unreadable(format!(
        "live session {} records the cwd {:?}, which is not an absolute path, so the \
         worktree it stands in cannot be ruled out; every worktree is kept (#12224)",
        record.id, record.cwd
    ))
}

/// Whether `cwd` is `candidate` or lies under it (#12224).
///
/// What: compared component-wise over the canonical and the raw spelling of
/// each side, as the claim overlap is, so a path that cannot be canonicalized
/// still matches on its raw form.
/// Test: `a_live_cwd_covers_only_the_tree_it_stands_in_12224`.
pub(crate) fn cwd_within(cwd: &Path, candidate: &Path) -> bool {
    let forms = |p: &Path| {
        [
            std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()),
            p.to_path_buf(),
        ]
    };
    let cwd_forms = forms(cwd);
    forms(candidate)
        .iter()
        .any(|c| cwd_forms.iter().any(|w| w.starts_with(c)))
}

/// The live cwds of one store read (#12224).
///
/// Why: the orphan sweep has no claim set; it reads the store itself, once
/// for the classification and again before its removals.
/// What: `Known` lists each live record's session id and `cwd`;
/// `Unverifiable` carries why nothing can be ruled out.
/// Test: `orphan_sweep_spares_a_live_records_cwd_12224`,
/// `orphan_sweep_keeps_every_tree_when_the_store_is_unreadable_12224`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiveCwds {
    /// Every live record's session id and `cwd`.
    Known(Vec<(String, PathBuf)>),
    /// No tree can be shown free of a live session; the text says why.
    Unverifiable(String),
}

impl LiveCwds {
    /// Build from a store read; `store_error` is the read failure, if any.
    pub(crate) fn of(records: &[SessionRecord], store_error: Option<&str>) -> Self {
        if let Some(e) = store_error {
            return Self::Unverifiable(format!(
                "the session store could not be read ({e}), so no live session's cwd can \
                 be ruled out; every worktree is kept (#12224)"
            ));
        }
        let mut known = Vec::new();
        for record in records {
            match live_cwd_of(record) {
                CwdRead::NotLive => {}
                CwdRead::Live(cwd) => known.push((record.id.to_string(), cwd)),
                CwdRead::Unreadable(reason) => return Self::Unverifiable(reason),
            }
        }
        Self::Known(known)
    }

    /// Why `candidate` is kept, or `None` when no live `cwd` is inside it.
    pub(crate) fn keeps(&self, candidate: &Path) -> Option<String> {
        match self {
            Self::Unverifiable(reason) => Some(reason.clone()),
            Self::Known(cwds) => {
                cwds.iter()
                    .find(|(_, cwd)| cwd_within(cwd, candidate))
                    .map(|(session, cwd)| {
                        format!(
                            "session {session}, whose record is not terminal, stands in {} (its \
                             cwd), inside this worktree (#12224)",
                            cwd.display()
                        )
                    })
            }
        }
    }

    /// [`Self::keeps`], logged and recorded in `out` as `"<path>: <reason>"`.
    /// `true` when the candidate is kept.
    pub(crate) fn kept(&self, candidate: &Path, out: &mut Vec<String>) -> bool {
        let Some(reason) = self.keeps(candidate) else {
            return false;
        };
        warn!(path = %candidate.display(), "prune-worktrees: worktree kept — {reason}");
        out.push(format!("{}: {reason}", candidate.display()));
        true
    }

    /// `paths` less every one [`Self::kept`] keeps, in order.
    pub(crate) fn keep_out(&self, paths: Vec<PathBuf>, out: &mut Vec<String>) -> Vec<PathBuf> {
        paths.into_iter().filter(|p| !self.kept(p, out)).collect()
    }
}

impl SessionManager {
    /// The live cwds in the store as it reads now (#12224).
    ///
    /// What: [`SessionManager::list`] reloads the store and serves its cached
    /// records when the reload fails; that failure is read back from
    /// [`SessionManager::store_health`] and makes the answer
    /// [`LiveCwds::Unverifiable`], because the cached set can miss a session.
    /// Test: `orphan_sweep_keeps_every_tree_when_the_store_is_unreadable_12224`.
    pub(crate) async fn live_cwds(&self) -> LiveCwds {
        let records = self.list().await;
        let store_error = self.store_health().await.map(|d| d.message);
        LiveCwds::of(&records, store_error.as_deref())
    }
}

#[cfg(test)]
#[path = "worktree_live_cwd_tests.rs"]
mod worktree_live_cwd_tests;
