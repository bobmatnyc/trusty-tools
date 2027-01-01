//! Tests for the live-cwd keep (#12224).

use std::path::{Path, PathBuf};

use super::{CwdRead, LiveCwds, cwd_within, live_cwd_of};
use crate::session_manager::record::{ManagedSessionState, SessionRecord};
use crate::session_manager::worktree_reclaim_claim::{
    ClaimLiveness, ClaimState, LiveClaims, WorkspaceClaim,
};

/// A live record standing in `cwd`, with no `workspace_path` (the adopt shape).
fn adopted(cwd: &Path, state: ManagedSessionState) -> SessionRecord {
    let mut record =
        crate::session_manager::tests::make_active_test_record("tm-cwd-12224", "adopted", "/x");
    record.cwd = cwd.to_path_buf();
    record.workspace_path = None;
    record.state = state;
    record
}

/// Why: the cwd claim must keep the tree a session stands in, and must NOT
/// act as a project-level claim: a cwd at the project root says nothing about
/// the worktrees under it, so it neither refuses them nor becomes #7652's
/// `ForeignNested`, which gate 4c reads.
/// Test: this function.
#[test]
fn a_live_cwd_covers_only_the_tree_it_stands_in_12224() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(tmp.path()).expect("canonicalize");
    let candidate = root.join("wt");
    let inside = candidate.join("sub");
    let sibling = root.join("wt2");
    std::fs::create_dir_all(&inside).expect("mkdir inside");
    std::fs::create_dir_all(&sibling).expect("mkdir sibling");

    assert!(cwd_within(&candidate, &candidate), "the tree itself");
    assert!(
        cwd_within(&inside, &candidate),
        "a directory under the tree"
    );
    assert!(!cwd_within(&root, &candidate), "the project root above it");
    assert!(
        !cwd_within(&sibling, &candidate),
        "a sibling sharing a prefix"
    );

    let at_root = LiveClaims::foreign(vec![WorkspaceClaim::cwd("s1", &root, ClaimLiveness::Live)]);
    assert_eq!(at_root.claim_state(&candidate), ClaimState::Unclaimed);

    let in_tree = LiveClaims::foreign(vec![WorkspaceClaim::cwd(
        "s1",
        &inside,
        ClaimLiveness::Live,
    )]);
    let refusal = in_tree.claim_state(&candidate).refusal(false);
    assert!(
        refusal.as_deref().is_some_and(|r| r.contains("s1")),
        "a live cwd inside the tree refuses and names the session: {refusal:?}"
    );

    let cwds = LiveCwds::of(&[adopted(&inside, ManagedSessionState::Active)], None);
    assert!(cwds.keeps(&candidate).is_some(), "{cwds:?}");
    assert_eq!(cwds.keeps(&sibling), None, "{cwds:?}");
}

/// Why: fail closed — a store that did not load, or a live record whose cwd
/// is not an absolute path, cannot show any tree free of a live session.
/// Test: this function.
#[test]
fn a_live_record_with_no_absolute_cwd_keeps_every_tree_12224() {
    let anywhere = PathBuf::from("/srv/projects/acme/.worktrees/any-12224");
    for cwd in [PathBuf::new(), PathBuf::from("relative/dir")] {
        let live = adopted(&cwd, ManagedSessionState::Active);
        assert!(
            matches!(live_cwd_of(&live), CwdRead::Unreadable(_)),
            "{cwd:?}"
        );
        let kept = LiveCwds::of(&[live], None).keeps(&anywhere);
        assert!(
            kept.as_deref()
                .is_some_and(|r| r.contains("not an absolute path")),
            "{cwd:?}: {kept:?}"
        );
        // #12224 critic: state is not liveness (#4288), so a `stopped`
        // record's unplaceable cwd keeps every tree too.
        let stopped = adopted(&cwd, ManagedSessionState::Stopped);
        assert!(
            matches!(live_cwd_of(&stopped), CwdRead::Unreadable(_)),
            "{cwd:?}"
        );
    }
    let kept = LiveCwds::of(&[], Some("corrupt")).keeps(&anywhere);
    assert!(
        kept.as_deref()
            .is_some_and(|r| r.contains("session store could not be read")),
        "{kept:?}"
    );
    let all = LiveClaims::foreign(vec![WorkspaceClaim::unverifiable("<u>")]);
    assert!(all.claim_state(&anywhere).refusal(false).is_some());
}

/// Why: the live rule is "not terminal" (#4288), the rule the guard's
/// `live_roots::session_roots` uses. A `stopped` record standing in a tree
/// keeps it; a `decommissioned` or `deleted` one keeps nothing, so the fix
/// does not keep every tree a tombstone ever stood in.
/// Test: this function.
#[test]
fn a_terminal_records_cwd_keeps_nothing_12224() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let tree = std::fs::canonicalize(tmp.path()).expect("canonicalize");
    for state in [
        ManagedSessionState::Stopped,
        ManagedSessionState::Errored,
        ManagedSessionState::Provisioning,
        ManagedSessionState::Active,
    ] {
        let record = adopted(&tree, state.clone());
        assert_eq!(
            live_cwd_of(&record),
            CwdRead::Live(tree.clone()),
            "{state:?}"
        );
        let cwds = LiveCwds::of(&[record], None);
        assert!(cwds.keeps(&tree).is_some(), "{state:?}: {cwds:?}");
    }
    for state in [
        ManagedSessionState::Decommissioned,
        ManagedSessionState::Deleted,
    ] {
        let record = adopted(&tree, state.clone());
        assert_eq!(live_cwd_of(&record), CwdRead::NotLive, "{state:?}");
        // A terminal record's unplaceable cwd keeps nothing either.
        let relative = adopted(Path::new("relative/dir"), state.clone());
        assert_eq!(live_cwd_of(&relative), CwdRead::NotLive, "{state:?}");
        let cwds = LiveCwds::of(&[record, relative], None);
        assert_eq!(cwds.keeps(&tree), None, "{state:?}: {cwds:?}");
    }
}
